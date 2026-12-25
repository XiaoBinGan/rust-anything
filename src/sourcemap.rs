//! Source maps (version 3): where a position in generated JavaScript came from.
//!
//! `profile` runs what the project runs, often JavaScript compiled from TypeScript (`node
//! dist/cli.js`). V8's profile names the compiled file; the map the compiler wrote for it names
//! the TypeScript source and line, which is what `analyze`, `bridge` and `go` work on. Only the
//! map a script names in its `sourceMappingURL` comment is read: a `.map` file beside a script
//! that does not name it may be from another build.

use std::iter::Peekable;
use std::path::{Component, Path, PathBuf};
use std::str::Bytes;

use serde_json::Value;

/// The largest script or map read, in bytes; a bigger one is left unmapped and the reason names
/// this limit.
pub const MAX_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Segment {
    /// 0-based generated column.
    column: u32,
    /// Source index, line and column (0-based); `None` for a segment that maps to no source.
    original: Option<(u32, u32, u32)>,
}

#[derive(Debug)]
pub struct SourceMap {
    /// Each source as a file, or `None` when it names none (a `webpack://` URL, a null entry).
    sources: Vec<Option<PathBuf>>,
    /// The text each source had when the map was written, when the map embeds it.
    contents: Vec<Option<String>>,
    /// Sources the map lists as third-party (`ignoreList`): a bundle's copy of a library.
    ignored: Vec<bool>,
    /// Segments of each generated line, by column.
    lines: Vec<Vec<Segment>>,
}

/// Where a generated position came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Original {
    pub file: PathBuf,
    /// 0-based, as V8 and the map count lines.
    pub line: u32,
    pub column: u32,
    /// The source's index in the map, for [`SourceMap::changed`].
    pub source: usize,
    /// The map lists the source as third-party (`ignoreList`).
    pub ignored: bool,
}

impl SourceMap {
    /// The map `script` names in its `sourceMappingURL` comment. `Ok(None)` when it names none;
    /// `Err` with the reason when it names one that cannot be read or is not a map this reads.
    pub fn for_script(script: &Path) -> Result<Option<SourceMap>, String> {
        let text = read_limited(script, "the script")?;
        let Some(url) = mapping_url(&text) else {
            return Ok(None);
        };
        let dir = script.parent().unwrap_or(Path::new("."));
        if let Some(data) = strip_scheme(url, "data:") {
            return SourceMap::parse(&data_url(data)?, dir).map(Some);
        }
        let path = if crate::walk::is_file_url(url) {
            PathBuf::from(
                crate::walk::file_url_path(url, dir)
                    .ok_or_else(|| format!("its map is at `{url}`, not in a file"))?,
            )
        } else if url.contains("://") {
            return Err(format!("its map is at `{url}`, not in a file"));
        } else {
            existing_or_decoded(dir, url)
        };
        let path = normalize(&path);
        let json = read_limited(&path, &format!("its map `{url}`"))?;
        SourceMap::parse(&json, path.parent().unwrap_or(dir)).map(Some)
    }

    /// Reads a map whose relative sources are relative to `base`, the folder the map is in.
    pub fn parse(text: &str, base: &Path) -> Result<SourceMap, String> {
        // A map may start with `)]}'` on a line of its own, against cross-site script inclusion.
        let text = match text.strip_prefix(")]}") {
            Some(rest) => rest.split_once('\n').map_or("", |(_, json)| json),
            None => text,
        };
        let map: Value =
            serde_json::from_str(text).map_err(|e| format!("its map is not JSON: {e}"))?;
        if map.get("sections").is_some() {
            return Err("its map is an index map (`sections`), which is not read".into());
        }
        if map["version"].as_u64() != Some(3) {
            return Err(format!(
                "its map is version {}, and only version 3 is read",
                map["version"]
            ));
        }
        let mappings = map["mappings"]
            .as_str()
            .ok_or("its map has no `mappings` text")?;
        let root = map["sourceRoot"].as_str().unwrap_or("");
        let sources: Vec<Option<PathBuf>> = map["sources"]
            .as_array()
            .ok_or("its map has no `sources` list")?
            .iter()
            .map(|s| s.as_str().and_then(|s| source_path(root, s, base)))
            .collect();
        let contents = map["sourcesContent"].as_array().map_or_else(Vec::new, |c| {
            c.iter().map(|v| v.as_str().map(str::to_string)).collect()
        });
        let mut ignored = vec![false; sources.len()];
        for list in ["ignoreList", "x_google_ignoreList"] {
            for i in map[list].as_array().into_iter().flatten() {
                if let Some(flag) = i
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .and_then(|i| ignored.get_mut(i))
                {
                    *flag = true;
                }
            }
        }
        let lines = decode(mappings, sources.len())?;
        Ok(SourceMap {
            sources,
            contents,
            ignored,
            lines,
        })
    }

    /// The original of a generated position (0-based line and column): the greatest mapped
    /// position at or before it, across lines. `None` when there is none, or when it maps to no
    /// source or to one that is not a file.
    pub fn original(&self, line: u32, column: u32) -> Option<Original> {
        let line = usize::try_from(line).ok()?;
        let last = self.lines.len().checked_sub(1)?;
        for l in (0..=line.min(last)).rev() {
            let segments = &self.lines[l];
            let segment = if l == line {
                match segments.partition_point(|s| s.column <= column) {
                    0 => continue,
                    i => segments[i - 1],
                }
            } else {
                match segments.last() {
                    Some(s) => *s,
                    None => continue,
                }
            };
            let (source, line, column) = segment.original?;
            let source = usize::try_from(source).ok()?;
            return Some(Original {
                file: self.sources.get(source)?.clone()?,
                line,
                column,
                source,
                ignored: self.ignored.get(source).copied().unwrap_or(false),
            });
        }
        None
    }

    /// The map's only source, when it has exactly one that is a file: a compiler that writes one
    /// script per source (tsc) gives the script's top level to it.
    pub fn only_source(&self) -> Option<(usize, &Path)> {
        match self.sources.as_slice() {
            [Some(file)] => Some((0, file.as_path())),
            _ => None,
        }
    }

    /// Whether source `index` on disk differs from the text the map embeds for it: the script was
    /// built from another version of it. `None` when the map does not embed the text or the file
    /// cannot be read.
    pub fn changed(&self, index: usize) -> Option<bool> {
        let embedded = self.contents.get(index)?.as_deref()?;
        let file = self.sources.get(index)?.as_ref()?;
        // Read as strict UTF-8, a source a Windows editor saved as UTF-16 gave `None` —
        // "cannot tell" — so a file edited since the build was never named; and a UTF-8 source
        // that carries a byte-order mark read as changed against text the compiler stored
        // without it. `read_source` decodes the first and `without_bom` settles the second.
        let (now, lossy) = crate::analyze::read_source(file)?;
        if lossy {
            return None;
        }
        Some(crate::lang::without_bom(&now) != crate::lang::without_bom(embedded))
    }
}

fn read_limited(path: &Path, what: &str) -> Result<String, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("{what} cannot be read: {e}"))?
        .len();
    if size > MAX_BYTES {
        return Err(format!(
            "{what} is {size} bytes, over the {MAX_BYTES}-byte limit for reading source maps"
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{what} cannot be read: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `url` without `scheme` at its start, ignoring ASCII case (URL schemes are case-insensitive).
fn strip_scheme<'a>(url: &'a str, scheme: &str) -> Option<&'a str> {
    url.get(..scheme.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(scheme))
        .map(|_| &url[scheme.len()..])
}

/// The last `sourceMappingURL` comment, provided no executable code follows it.
fn mapping_url(text: &str) -> Option<&str> {
    let mut found = None;
    let mut in_block_comment = false;
    for line in text.lines() {
        let mut rest = line.trim_start();
        loop {
            if rest.is_empty() {
                break;
            }
            if in_block_comment {
                let Some(end) = rest.find("*/") else {
                    break;
                };
                rest = &rest[end + 2..];
                in_block_comment = false;
                continue;
            }
            if let Some(comment) = rest.strip_prefix("//") {
                if let Some(url) = comment
                    .strip_prefix('#')
                    .or_else(|| comment.strip_prefix('@'))
                    .and_then(|rest| rest.trim_start().strip_prefix("sourceMappingURL="))
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                {
                    found = Some(url);
                }
                break;
            }
            if let Some(comment) = rest.strip_prefix("/*") {
                if let Some(end) = comment.find("*/") {
                    rest = &comment[end + 2..];
                    continue;
                }
                in_block_comment = true;
                break;
            }
            // Any code after an annotation makes that annotation stale.
            found = None;
            break;
        }
    }
    found
}

/// The JSON of a `data:` URL, after `data:`.
fn data_url(data: &str) -> Result<String, String> {
    let (meta, payload) = data
        .split_once(',')
        .ok_or("its inline map is a `data:` URL without a `,`")?;
    let bytes = if meta.split(';').any(|p| p.eq_ignore_ascii_case("base64")) {
        base64(payload)?
    } else {
        percent_encoding::percent_decode_str(payload).collect()
    };
    String::from_utf8(bytes).map_err(|_| "its inline map is not UTF-8 text".to_string())
}

fn base64_digit(b: u8) -> Option<u8> {
    Some(match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    })
}

fn base64(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut padding = 0;
    for b in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        if b == b'=' && padding < 2 {
            padding += 1;
            continue;
        }
        if padding != 0 {
            return Err("unexpected data after inline map padding".into());
        }
        let digit = base64_digit(b)
            .ok_or_else(|| format!("its inline map holds `{}`, not base64", char::from(b)))?;
        acc = (acc << 6) | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).unwrap_or(0));
            acc &= (1 << bits) - 1;
        }
    }
    // Unpadded encodings are valid too. One residual sextet is never a complete byte.
    if bits == 6 || acc != 0 || (padding != 0 && bits != padding * 2) {
        return Err("invalid final base64 group in inline map".into());
    }
    Ok(out)
}

/// Joins the map's `sourceRoot` and a source, and resolves it against the map's folder. `None`
/// for a source that is not a file (`webpack://`, `http://`).
fn source_path(root: &str, source: &str, base: &Path) -> Option<PathBuf> {
    if crate::walk::is_file_url(source) {
        return crate::walk::file_url_path(source, base).map(|p| normalize(Path::new(&p)));
    }
    if source.contains("://") || strip_scheme(source, "data:").is_some() {
        return None;
    }
    let joined = match root {
        "" => source.to_string(),
        r if r.ends_with('/') => format!("{r}{source}"),
        r => format!("{r}/{source}"),
    };
    if crate::walk::is_file_url(&joined) {
        return crate::walk::file_url_path(&joined, base).map(|p| normalize(Path::new(&p)));
    }
    if joined.contains("://") || strip_scheme(&joined, "data:").is_some() {
        return None;
    }
    Some(normalize(&existing_or_decoded(base, &joined)))
}

/// A relative URL as a path under `dir`: as written when that file exists (a compiler that does
/// not percent-encode), else percent-decoded.
fn existing_or_decoded(dir: &Path, url: &str) -> PathBuf {
    let raw = dir.join(url);
    if raw.exists() {
        return raw;
    }
    dir.join(
        percent_encoding::percent_decode_str(url)
            .decode_utf8_lossy()
            .as_ref(),
    )
}

/// `a/./b/../c` as `a/c`, without asking the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn decode(mappings: &str, sources: usize) -> Result<Vec<Vec<Segment>>, String> {
    let bad = |what: &str| format!("its map's `mappings` {what}");
    let mut lines = Vec::new();
    // Every field but the generated column runs on across lines.
    let (mut source, mut line, mut column) = (0i64, 0i64, 0i64);
    for text in mappings.split(';') {
        let mut segments: Vec<Segment> = Vec::new();
        let mut generated = 0i64;
        for segment in text.split(',').filter(|s| !s.is_empty()) {
            let mut fields = [0i64; 5];
            let mut n = 0;
            let mut bytes = segment.bytes().peekable();
            while bytes.peek().is_some() {
                if n == fields.len() {
                    return Err(bad("hold a segment with more than 5 fields"));
                }
                fields[n] = vlq(&mut bytes).map_err(|e| bad(&e))?;
                n += 1;
            }
            generated += fields[0];
            let original = match n {
                1 => None,
                4 | 5 => {
                    source += fields[1];
                    line += fields[2];
                    column += fields[3];
                    let (Ok(s), Ok(l), Ok(c)) = (
                        u32::try_from(source),
                        u32::try_from(line),
                        u32::try_from(column),
                    ) else {
                        return Err(bad("go below zero"));
                    };
                    if usize::try_from(s).unwrap_or(usize::MAX) >= sources {
                        return Err(bad(&format!("name source {s} of a list of {sources}")));
                    }
                    Some((s, l, c))
                }
                _ => return Err(bad(&format!("hold a segment with {n} fields"))),
            };
            let column = u32::try_from(generated).map_err(|_| bad("go below zero"))?;
            if let Some(last) = segments.last()
                && column < last.column
            {
                return Err(bad("hold segments whose generated columns go backwards"));
            }
            segments.push(Segment { column, original });
        }
        lines.push(segments);
    }
    Ok(lines)
}

/// One base64 VLQ number.
fn vlq(bytes: &mut Peekable<Bytes<'_>>) -> Result<i64, String> {
    let mut value: i64 = 0;
    let mut shift = 0;
    loop {
        let b = bytes.next().ok_or("end inside a number")?;
        let digit = base64_digit(b).ok_or_else(|| format!("hold `{}`", char::from(b)))?;
        if shift > 55 {
            return Err("hold a number too large to be a position".into());
        }
        value |= i64::from(digit & 31) << shift;
        shift += 5;
        if digit & 32 == 0 {
            break;
        }
    }
    Ok(if value & 1 == 1 {
        -(value >> 1)
    } else {
        value >> 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(json: &str) -> SourceMap {
        SourceMap::parse(json, Path::new("/repo/dist")).unwrap()
    }

    #[test]
    fn inline_map_requires_complete_base64() {
        for invalid in ["Zg==extra", "Zg=", "Zg===", "Z", "Zm9v=", "Zh==", "=a"] {
            assert!(base64(invalid).is_err(), "{invalid}");
        }
        for valid in ["Zg", "Zg==", "Zg= \n="] {
            assert_eq!(base64(valid).unwrap(), b"f");
        }
        assert_eq!(base64("Zm8=").unwrap(), b"fo");
    }

    #[test]
    fn numbers_decode_as_base64_vlq() {
        let read = |s: &str| vlq(&mut s.bytes().peekable()).unwrap();
        assert_eq!(read("A"), 0);
        assert_eq!(read("C"), 1);
        assert_eq!(read("D"), -1);
        assert_eq!(read("gB"), 16);
        assert_eq!(read("2H"), 123);
        assert_eq!(read("+/D"), 2047);
        assert_eq!(read("//D"), -2047);
        assert!(
            vlq(&mut "g".bytes().peekable()).is_err(),
            "ends inside a number"
        );
    }

    #[test]
    fn a_position_maps_to_the_greatest_segment_at_or_before_it() {
        // Line 0: column 0 -> src/a.ts 0:0, column 9 -> 2:4. Line 1: nothing. Line 2: column 2
        // maps to no source.
        let m =
            map(r#"{"version":3,"sources":["../src/a.ts"],"names":[],"mappings":"AAAA,SAEI;;E"}"#);
        let at = |line, column| m.original(line, column).map(|o| (o.line, o.column));
        assert_eq!(at(0, 0), Some((0, 0)));
        assert_eq!(at(0, 8), Some((0, 0)));
        assert_eq!(at(0, 9), Some((2, 4)));
        assert_eq!(at(0, 40), Some((2, 4)));
        assert_eq!(
            at(1, 3),
            Some((2, 4)),
            "a line with no segment takes the line above"
        );
        assert_eq!(at(2, 0), Some((2, 4)), "before the line's first segment");
        assert_eq!(at(2, 5), None, "a segment that maps to no source");
        assert_eq!(
            m.original(0, 9).unwrap().file,
            PathBuf::from("/repo/src/a.ts")
        );
    }

    #[test]
    fn fields_run_on_across_lines_and_the_column_starts_over() {
        // Line 0 at column 4 -> 1:2; line 1 at column 0 -> 1+2=3 : 2+0=2.
        let m = map(r#"{"version":3,"sources":["a.ts"],"mappings":"IACE;AAEA"}"#);
        assert_eq!(m.original(0, 4).map(|o| (o.line, o.column)), Some((1, 2)));
        assert_eq!(m.original(1, 0).map(|o| (o.line, o.column)), Some((3, 2)));
        assert_eq!(
            m.original(1, 0).unwrap().file,
            PathBuf::from("/repo/dist/a.ts")
        );
    }

    #[test]
    fn sources_join_the_source_root_and_leave_urls_out() {
        let m = map(
            r#"{"version":3,"sourceRoot":"../src/","sources":["a.ts","webpack://app/b.ts",null,"c%20d.ts"],"mappings":"AAAA,CCAA,CEAA"}"#,
        );
        assert_eq!(m.sources[0], Some(PathBuf::from("/repo/src/a.ts")));
        assert_eq!(m.sources[1], None);
        assert_eq!(m.sources[2], None);
        assert_eq!(m.sources[3], Some(PathBuf::from("/repo/src/c d.ts")));
        assert_eq!(m.original(0, 1), None, "a source that is not a file");
    }

    #[test]
    fn source_roots_accept_case_insensitive_file_urls() {
        for remote in ["FILE://server/a.ts", "https://example.org/a.ts", "DATA:abc"] {
            assert_eq!(
                source_path("FILE:///repo/src", remote, Path::new("/repo")),
                None
            );
        }
        for root in [
            "file:///repo/src",
            "FILE:///repo/src",
            "File:///repo/src",
            "fIlE:///repo/src",
        ] {
            assert_eq!(
                source_path(root, "a%20b.ts", Path::new("/repo/dist")),
                Some(PathBuf::from("/repo/src/a b.ts"))
            );
        }
        assert_eq!(
            source_path("https://example.com/src", "a.ts", Path::new("/repo/dist")),
            None
        );
    }

    #[test]
    fn maps_this_cannot_read_say_why() {
        let err = |json: &str| SourceMap::parse(json, Path::new("/repo")).unwrap_err();
        assert!(err(r#"{"version":3,"sections":[]}"#).contains("index map"));
        assert!(err(r#"{"version":2,"sources":[],"mappings":""}"#).contains("version 2"));
        assert!(
            err(r#"{"version":3,"sources":["a.ts"],"mappings":"AACA,AA"}"#).contains("2 fields")
        );
        assert!(
            err(r#"{"version":3,"sources":["a.ts"],"mappings":"ACAA"}"#)
                .contains("source 1 of a list of 1")
        );
        assert!(err("not json").contains("not JSON"));
    }

    #[test]
    fn mappings_whose_generated_columns_go_backwards_are_refused() {
        // `CAAA,DAAA` walks column 1 then column 0; the decoder used to sort
        // the segments instead of refusing the malformed map.
        let err = SourceMap::parse(
            r#"{"version":3,"sources":["a.ts"],"mappings":"CAAA,DAAA"}"#,
            Path::new("/repo"),
        )
        .unwrap_err();
        assert!(err.contains("go backwards"), "{err}");
        // A valid map still decodes, in its original order.
        let m = map(r#"{"version":3,"sources":["a.ts"],"mappings":"AAAA,SAEI;;E"}"#);
        assert_eq!(m.original(0, 9).map(|o| (o.line, o.column)), Some((2, 4)));
    }

    #[test]
    fn sources_on_the_ignore_list_are_marked() {
        let m = map(
            r#"{"version":3,"sources":["a.ts","vendor/lib.js"],"ignoreList":[1],"mappings":"AAAA,CCAA"}"#,
        );
        assert!(!m.original(0, 0).unwrap().ignored);
        assert!(m.original(0, 1).unwrap().ignored);
    }

    #[test]
    fn the_cross_site_prefix_is_skipped() {
        let m = map(")]}'\n{\"version\":3,\"sources\":[\"a.ts\"],\"mappings\":\"AAAA\"}");
        assert!(m.original(0, 0).is_some());
    }

    #[test]
    fn a_script_names_its_map_in_its_last_comment() {
        assert_eq!(
            mapping_url("x();\n//# sourceMappingURL=a.js.map\n"),
            Some("a.js.map")
        );
        assert_eq!(mapping_url("//@ sourceMappingURL=old.map"), Some("old.map"));
        assert_eq!(
            mapping_url(
                "//# sourceMappingURL=first.map\ny();\n  //# sourceMappingURL=last.map  \n"
            ),
            Some("last.map")
        );
        assert_eq!(
            mapping_url("//# sourceMappingURL=stale.map\nconst x = 1;"),
            None,
            "executable code after the annotation makes it stale"
        );
        assert_eq!(
            mapping_url("//# sourceMappingURL=a.map\n// trailing comment\n"),
            Some("a.map"),
            "line comments after the annotation do not invalidate it"
        );
        assert_eq!(
            mapping_url("x();\n//# sourceMappingURL=a.map\n//# sourceURL=a.js\n//#endregion\n"),
            Some("a.map"),
            "another `//#` comment after the annotation does not invalidate it"
        );
        assert_eq!(
            mapping_url("//# sourceMappingURL=a.map\n/* trailing\n comment */\n"),
            Some("a.map"),
            "block comments after the annotation do not invalidate it"
        );
        assert_eq!(
            mapping_url("/*\n//# sourceMappingURL=fake.map\n*/\nconst x = 1;"),
            None,
            "directive-looking text inside a block comment is not an annotation"
        );
        assert_eq!(mapping_url("const s = '//# sourceMappingURL=x';"), None);
        assert_eq!(mapping_url("x();"), None);
    }

    #[test]
    fn a_script_with_an_inline_map_is_read() {
        let dir = crate::app::temp_dir("sourcemap-inline").unwrap();
        let json = r#"{"version":3,"sources":["../src/a.ts"],"sourcesContent":["export const a = 1;\n"],"mappings":"AAAA"}"#;
        let encoded = {
            const DIGITS: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for chunk in json.as_bytes().chunks(3) {
                let n = chunk
                    .iter()
                    .enumerate()
                    .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
                for i in 0..=chunk.len() {
                    out.push(char::from(DIGITS[((n >> (18 - 6 * i)) & 63) as usize]));
                }
            }
            while !out.len().is_multiple_of(4) {
                out.push('=');
            }
            out
        };
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("dist/a.js"),
            format!("exports.a = 1;\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,{encoded}\n"),
        )
        .unwrap();
        std::fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();
        let m = SourceMap::for_script(&dir.join("dist/a.js"))
            .unwrap()
            .unwrap();
        let original = m.original(0, 0).unwrap();
        let unchanged = m.changed(original.source);
        std::fs::write(dir.join("src/a.ts"), "export const a = 2;\n").unwrap();
        let changed = m.changed(original.source);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(original.file, normalize(&dir.join("src/a.ts")));
        assert_eq!(unchanged, Some(false));
        assert_eq!(
            changed,
            Some(true),
            "the source is no longer what was built"
        );
    }

    #[test]
    fn a_script_reads_a_map_with_an_uppercase_file_scheme() {
        let dir = crate::app::temp_dir("sourcemap-file-url-case").unwrap();
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(
            dir.join("dist/a.js"),
            format!(
                "//# sourceMappingURL=FILE://{}\n",
                dir.join("dist/a.js.map").display()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("dist/a.js.map"),
            r#"{"version":3,"sources":["../src/a.ts"],"mappings":"AAAA"}"#,
        )
        .unwrap();
        let result = SourceMap::for_script(&dir.join("dist/a.js"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(result.is_ok_and(|map| map.is_some()));
    }

    #[test]
    fn a_script_without_a_comment_has_no_map_even_beside_one() {
        let dir = crate::app::temp_dir("sourcemap-none").unwrap();
        std::fs::write(dir.join("a.js"), "exports.a = 1;\n").unwrap();
        std::fs::write(
            dir.join("a.js.map"),
            r#"{"version":3,"sources":["a.ts"],"mappings":"AAAA"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("b.js"), "//# sourceMappingURL=missing.map\n").unwrap();
        std::fs::write(
            dir.join("c.js"),
            "//# sourceMappingURL=https://cdn.example/c.map\n",
        )
        .unwrap();
        let none = SourceMap::for_script(&dir.join("a.js"));
        let missing = SourceMap::for_script(&dir.join("b.js"));
        let remote = SourceMap::for_script(&dir.join("c.js"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(none, Ok(None)));
        assert!(
            missing
                .as_ref()
                .is_err_and(|e| e.contains("its map `missing.map` cannot be read")),
            "{missing:?}"
        );
        assert!(
            remote.as_ref().is_err_and(|e| e.contains("not in a file")),
            "{remote:?}"
        );
    }

    #[test]
    fn url_schemes_are_case_insensitive() {
        let dir = crate::app::temp_dir("sourcemap-scheme").unwrap();
        let map_json = r#"{"version":3,"sources":["../src/a.ts"],"mappings":"AAAA"}"#;
        std::fs::write(dir.join("a.js.map"), map_json).unwrap();
        let file_url = format!("FILE://{}", dir.join("a.js.map").display());
        std::fs::write(
            dir.join("a.js"),
            format!("exports.a = 1;\n//# sourceMappingURL={file_url}\n"),
        )
        .unwrap();
        let external = SourceMap::for_script(&dir.join("a.js")).unwrap().unwrap();
        assert!(external.original(0, 0).is_some());

        let inline = r#"{"version":3,"sources":["a.ts"],"mappings":"AAAA"}"#;
        let encoded: String = inline
            .bytes()
            .map(|b| format!("%{b:02X}"))
            .collect::<Vec<_>>()
            .join("");
        std::fs::write(
            dir.join("b.js"),
            format!("//# sourceMappingURL=DATA:application/json,{encoded}\n"),
        )
        .unwrap();
        let inline = SourceMap::for_script(&dir.join("b.js")).unwrap().unwrap();
        assert!(inline.original(0, 0).is_some());

        let m = map(
            r#"{"version":3,"sourceRoot":"FILE:///repo/","sources":["src/a.ts"],"mappings":"AAAA"}"#,
        );
        let remote =
            map(r#"{"version":3,"sources":["HTTPS://cdn.example/x.ts"],"mappings":"AAAA"}"#);
        let data = map(r#"{"version":3,"sources":["DATA:text/plain,x"],"mappings":"AAAA"}"#);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(m.sources[0], Some(PathBuf::from("/repo/src/a.ts")));
        assert_eq!(remote.sources[0], None);
        assert_eq!(data.sources[0], None);
    }

    #[test]
    fn paths_normalise_without_the_file_system() {
        assert_eq!(
            normalize(Path::new("/repo/dist/../src/./a.ts")),
            PathBuf::from("/repo/src/a.ts")
        );
        assert_eq!(
            normalize(Path::new("../../a.ts")),
            PathBuf::from("../../a.ts")
        );
        assert_eq!(normalize(Path::new("/../a.ts")), PathBuf::from("/a.ts"));
    }
    /// A source a Windows editor saved as UTF-16 with a byte-order mark, edited after the build.
    /// Read as strict UTF-8 it gave `None` — no answer — so the file was never named as changed
    /// and `profile` printed the lines of the version that ran as if they were the source's.
    #[test]
    fn an_edited_source_saved_as_utf16_is_reported_as_changed() {
        let dir = crate::app::temp_dir("sourcemap-utf16").unwrap();
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("dist/a.js"),
            "exports.a = 1;\n//# sourceMappingURL=a.js.map\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("dist/a.js.map"),
            r#"{"version":3,"sources":["../src/a.ts"],"sourcesContent":["export const a = 1;\n"],"mappings":"AAAA"}"#,
        )
        .unwrap();
        let utf16 = |text: &str| {
            let mut bytes = vec![0xff, 0xfe];
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes
        };
        std::fs::write(dir.join("src/a.ts"), utf16("export const a = 1;\n")).unwrap();
        let map = SourceMap::for_script(&dir.join("dist/a.js"))
            .unwrap()
            .unwrap();
        let unchanged = map.changed(0);
        std::fs::write(dir.join("src/a.ts"), utf16("export const a = 2;\n")).unwrap();
        let changed = map.changed(0);
        std::fs::write(dir.join("src/a.ts"), "\u{feff}export const a = 1;\n").unwrap();
        assert_eq!(
            map.changed(0),
            Some(false),
            "a UTF-8 BOM alone is immaterial"
        );
        std::fs::write(dir.join("src/a.ts"), b"// caf\xe9\n").unwrap();
        assert_eq!(
            map.changed(0),
            None,
            "lossy decoding cannot establish equality"
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            unchanged,
            Some(false),
            "the text the map embeds, saved as UTF-16"
        );
        assert_eq!(
            changed,
            Some(true),
            "the source is no longer what was built"
        );
    }
}
