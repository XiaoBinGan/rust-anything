//! Whether two answers of the original to one call are the same, under the settings `diff` uses.
//! The port is never asked: what this decides cannot depend on it.

use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};

use crate::bridge::Manifest;
use crate::lang::Lang;

const EFFECTS: [&str; 5] = [
    "post",
    "args_after",
    "kwargs_after",
    "stdout",
    "stdout_empty",
];

pub(crate) struct Answers {
    language: Lang,
    messages: bool,
    any_order: bool,
    tolerance: Option<f64>,
}

impl Answers {
    pub(crate) fn of(m: &Manifest) -> Self {
        Self {
            language: m.language,
            messages: m.messages || (crate::recording::by_text(m.language) && !m.no_messages),
            any_order: m.ignore_key_order,
            tolerance: m.float_tolerance,
        }
    }

    pub(crate) fn same(&self, recorded: &Value, now: &Value) -> bool {
        let (want, got) = (
            self.outcome(recorded, recorded),
            self.outcome(now, recorded),
        );
        let equal = crate::fuzz::norm_for_language(&want, self.language)
            == crate::fuzz::norm_for_language(&got, self.language)
            && (self.any_order || crate::mismatch::same_object_order(&want, &got));
        equal
            || self.tolerance.is_some_and(|t| {
                crate::tolerance::values_close_with_order(
                    &want,
                    &got,
                    t,
                    self.any_order,
                    self.language == Lang::Python,
                )
            })
    }

    fn outcome(&self, case: &Value, recorded: &Value) -> Value {
        let mut out = serde_json::Map::new();
        if let Some(steps) = case["results"].as_array() {
            let wanted = recorded["results"].as_array();
            let steps = steps.iter().enumerate().map(|(i, step)| {
                let recorded = wanted.and_then(|w| w.get(i)).unwrap_or(step);
                let mut out = self.step(step, recorded);
                for key in ["args_after", "stdout"] {
                    if let Some(v) = step.get(key) {
                        out.insert(key.into(), v.clone());
                    }
                }
                Value::Object(out)
            });
            out.insert("results".into(), steps.collect());
            return Value::Object(out);
        }
        out.extend(self.step(case, recorded));
        if recorded.get("post").is_some() {
            for key in EFFECTS {
                if let Some(v) = case.get(key) {
                    out.insert(key.into(), v.clone());
                }
            }
        }
        Value::Object(out)
    }

    fn step(&self, step: &Value, recorded: &Value) -> serde_json::Map<String, Value> {
        let mut out = serde_json::Map::new();
        for key in ["ok", "panic", "output", "sentinel"] {
            if let Some(v) = step.get(key) {
                out.insert(key.into(), v.clone());
            }
        }
        for key in ["error_type", "error_base"] {
            if let Some(v) = step.get(key).filter(|_| recorded.get(key).is_some()) {
                out.insert(key.into(), v.clone());
            }
        }
        if let Some(error) = step.get("error") {
            out.insert(
                "error".into(),
                if self.messages {
                    error.clone()
                } else {
                    self.class_of(error)
                },
            );
        }
        out
    }

    fn class_of(&self, error: &Value) -> Value {
        if self.language != Lang::Python {
            return json!(true);
        }
        match error.as_str() {
            Some(text) => json!(text.split(':').next()),
            None => {
                let details = &error["$error"];
                json!([
                    details["type"],
                    details["args"],
                    details["filename"],
                    details["filename2"],
                    details["winerror"]
                ])
            }
        }
    }
}

pub(crate) struct Given(HashMap<String, VecDeque<Value>>, Lang);

impl Given {
    pub(crate) fn of(text: &str, language: Lang) -> Self {
        let mut by_id: HashMap<String, VecDeque<Value>> = HashMap::new();
        for (_, c) in crate::fuzz::lines(text) {
            by_id
                .entry(crate::fuzz::case_id_for_language(&c, language))
                .or_default()
                .push_back(c);
        }
        Self(by_id, language)
    }

    pub(crate) fn take(&mut self, case: &Value) -> Option<Value> {
        self.0
            .get_mut(&crate::fuzz::case_id_for_language(case, self.1))?
            .pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(language: &str, settings: Value) -> Answers {
        let mut m = json!({
            "schema": "x", "root": "/", "unit": "a", "language": language, "kind": "napi",
            "crate_name": "a-rs", "exports": [],
        });
        for (k, v) in settings.as_object().unwrap() {
            m[k] = v.clone();
        }
        Answers::of(&serde_json::from_value(m).unwrap())
    }

    #[test]
    fn two_answers_are_compared_as_diff_compares_the_port() {
        let exact = answers("ts", json!({}));
        let a = json!({ "fn": "f", "args": [1], "ok": { "a": 1, "b": 2.0 }, "post": true });
        let mut b =
            json!({ "fn": "f", "args": [1], "ok": { "a": 1.0, "b": 2 }, "post": true, "from": {} });
        assert!(exact.same(&a, &b));
        b["stdout"] = json!("noise");
        assert!(
            !exact.same(&a, &b),
            "what a call prints is part of its answer"
        );
        let swapped = json!({ "ok": { "b": 2, "a": 1 }, "post": true });
        assert!(!exact.same(&a, &swapped));
        assert!(answers("ts", json!({ "ignore_key_order": true })).same(&a, &swapped));
        let (x, y) = (json!({ "ok": 0.1 }), json!({ "ok": 0.10000000000000002 }));
        assert!(!exact.same(&x, &y));
        assert!(answers("ts", json!({ "float_tolerance": 1e-9 })).same(&x, &y));
    }

    #[test]
    fn error_text_counts_only_where_the_gate_compares_it() {
        let error = |text: &str, kind: &str| json!({ "error": text, "error_type": kind });
        let (a, b) = (error("no /tmp/1", "Error"), error("no /tmp/2", "Error"));
        assert!(answers("ts", json!({})).same(&a, &b));
        assert!(!answers("ts", json!({ "messages": true })).same(&a, &b));
        assert!(!answers("ts", json!({})).same(&a, &error("no /tmp/1", "RangeError")));
        assert!(!answers("ts", json!({})).same(&a, &json!({ "ok": 1 })));
        let py = answers("python", json!({}));
        assert!(py.same(
            &json!({ "error": "ValueError: a" }),
            &json!({ "error": "ValueError: b" })
        ));
        assert!(!py.same(
            &json!({ "error": "ValueError: a" }),
            &json!({ "error": "KeyError: a" })
        ));
        let args =
            |n: i32| json!({ "error": { "$error": { "type": "E", "message": "m", "args": [n] } } });
        assert!(py.same(&args(1), &args(1)) && !py.same(&args(1), &args(2)));
        let missing = json!({"error": {"$error": {"type": "FileNotFoundError",
            "args": [2, "missing"], "filename": "src", "filename2": "dst", "winerror": 2}}});
        for key in ["filename", "filename2", "winerror"] {
            let mut changed = missing.clone();
            changed["error"]["$error"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(!py.same(&missing, &changed), "{key}");
        }
    }

    #[test]
    fn an_older_recording_is_compared_on_what_it_holds() {
        let a = answers("ts", json!({}));
        assert!(a.same(
            &json!({ "ok": 1 }),
            &json!({ "ok": 1, "post": true, "stdout": "x" })
        ));
        assert!(!a.same(&json!({ "ok": 1 }), &json!({ "ok": 2, "post": true })));
        assert!(a.same(
            &json!({ "error": "x" }),
            &json!({ "error": "x", "error_type": "TypeError" })
        ));
    }

    #[test]
    fn class_steps_are_compared_and_the_snapshot_is_not() {
        let a = answers("ts", json!({}));
        let run = |second: Value| json!({ "class": "C", "results": [{ "ok": true }, second] });
        let mut first = run(json!({ "ok": 3 }));
        first["state"] = json!({ "n": 1 });
        assert!(a.same(&first, &run(json!({ "ok": 3 }))));
        assert!(!a.same(&first, &run(json!({ "ok": 4 }))));
        assert!(!a.same(
            &first,
            &json!({ "class": "C", "results": [{ "error": "x" }] })
        ));
    }

    #[test]
    fn a_class_step_keeps_what_it_printed_and_changed() {
        let go = answers("go", json!({}));
        let run = |printed: &str, after: Value| {
            json!({
                "class": "C",
                "ctor": [],
                "calls": [{ "method": "m", "args": [] }],
                "results": [
                    { "ok": true },
                    { "ok": 1, "stdout": printed, "args_after": after }
                ]
            })
        };
        let a = run("x", json!([[2]]));
        assert!(
            !go.same(&a, &run("y", json!([[2]]))),
            "what a class method prints is part of its answer"
        );
        assert!(
            !go.same(&a, &run("x", json!([[3]]))),
            "what a class method changes is part of its answer"
        );
        assert!(go.same(&a, &run("x", json!([[2]]))));
    }

    #[test]
    fn each_answer_is_taken_once() {
        let line = r#"{"fn":"f","args":[1],"ok":1}"#;
        let mut given = Given::of(line, Lang::Ts);
        let case = json!({ "fn": "f", "args": [1] });
        assert!(given.take(&case).is_some() && given.take(&case).is_none());
    }
}
