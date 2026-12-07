/**
 * Maskito's behaviour with plain-data arguments, so that it can cross a bridge and be recorded:
 * a mask is described by a `MaskSpec` (which kit generator and its params, or a pattern of fixed
 * characters and regex sources) instead of an options object full of closures and RegExps.
 *
 * Every function builds the options with Maskito's own generators and calls Maskito's own code.
 * What the adapter adds is the checks at the top of each function: they reject a spec or a
 * selection outside the domain below with a `TypeError` or `RangeError`, so that the domain is
 * written down in one place, and the Rust port refuses exactly the same calls.
 *
 * Domain, and why:
 * - selections are what a text field can have: integers with `0 <= from <= to <= value.length`;
 * - `locale` is not accepted (the locale-derived params come from V8's ICU data);
 * - regex flags are a subset of `gimsy` (no unicode mode);
 * - every other value of the declared types is accepted, `null` is not.
 */
import {maskitoTransform, type MaskitoOptions} from '@maskito/core';
import {
    maskitoDate,
    maskitoDateRange,
    maskitoDateTime,
    maskitoNumber,
    maskitoParseDate,
    maskitoParseDateTime,
    maskitoParseNumber,
    maskitoParseTime,
    maskitoPostfixPostprocessorGenerator,
    maskitoPrefixPostprocessorGenerator,
    maskitoStringifyDate,
    maskitoStringifyDateTime,
    maskitoStringifyNumber,
    maskitoStringifyTime,
    maskitoTime,
} from '@maskito/kit';

/** A text field's value and selection. */
export interface State {
    value: string;
    selection: [number, number];
}

export type NegativePattern = 'minusFirst' | 'prefixFirst';

export interface NumberParams {
    min?: bigint | number;
    max?: bigint | number;
    decimalSeparator?: string;
    decimalPseudoSeparators?: string[];
    thousandSeparator?: string;
    prefix?: string;
    postfix?: string;
    minusSign?: string;
    minusPseudoSigns?: string[];
    maximumFractionDigits?: number;
    minimumFractionDigits?: number;
    negativePattern?: NegativePattern;
}

export type DateMode =
    | 'dd/mm'
    | 'dd/mm/yyyy'
    | 'mm/dd'
    | 'mm/dd/yyyy'
    | 'mm/yy'
    | 'mm/yyyy'
    | 'yyyy'
    | 'yyyy/mm'
    | 'yyyy/mm/dd';

export interface DateParams {
    mode: DateMode;
    separator?: string;
    min?: Date;
    max?: Date;
}

export type TimeMode =
    | 'HH AA'
    | 'HH:MM AA'
    | 'HH:MM:SS AA'
    | 'HH:MM:SS.MSS AA'
    | 'HH:MM:SS.MSS'
    | 'HH:MM:SS'
    | 'HH:MM'
    | 'HH'
    | 'MM:SS.MSS'
    | 'MM:SS'
    | 'SS.MSS';

export interface TimeSegments {
    hours?: number;
    minutes?: number;
    seconds?: number;
    milliseconds?: number;
}

export interface TimeParams {
    mode: TimeMode;
    separators?: string[];
    dayPeriod?: [string, string];
    timeSegmentMaxValues?: TimeSegments;
    timeSegmentMinValues?: TimeSegments;
    step?: number;
    prefix?: string;
    postfix?: string;
}

export interface DateTimeParams {
    dateMode: DateMode;
    timeMode?: TimeMode;
    dateSeparator?: string;
    timeSeparators?: string[];
    dateTimeSeparator?: string;
    dayPeriod?: [string, string];
    timeStep?: number;
    min?: Date;
    max?: Date;
}

export interface DateSegments {
    day?: number;
    month?: number;
    year?: number;
}

export interface DateRangeParams {
    mode: DateMode;
    dateSeparator?: string;
    rangeSeparator?: string;
    min?: Date;
    max?: Date;
    minLength?: DateSegments;
    maxLength?: DateSegments;
}

/** A RegExp, as its source and flags. */
export interface RegexSpec {
    source: string;
    flags?: string;
}

/** A fixed character (a string) or a character constraint (a regex). */
export type MaskItem = RegexSpec | string;

export type OverwriteMode = 'replace' | 'shift';

/** A mask of your own: Maskito's `mask` with the prefix and postfix postprocessors of the kit. */
export interface PatternParams {
    mask: MaskItem[] | RegexSpec;
    overwriteMode?: OverwriteMode;
    prefix?: string;
    postfix?: string;
}

export type MaskSpec =
    | {kind: 'date'; params: DateParams}
    | {kind: 'dateRange'; params: DateRangeParams}
    | {kind: 'dateTime'; params: DateTimeParams}
    | {kind: 'number'; params: NumberParams}
    | {kind: 'pattern'; params: PatternParams}
    | {kind: 'time'; params: TimeParams};

/** `maskitoTransform(value, options)` with fresh options for `spec`. */
export function transform(spec: MaskSpec, value: string): string {
    return maskitoTransform(value, optionsOf(spec));
}

/** `maskitoTransform({value, selection}, options)` with fresh options for `spec`. */
export function transformState(
    spec: MaskSpec,
    value: string,
    from: number,
    to: number,
): State {
    const options = optionsOf(spec);

    checkSelection(value, from, to);

    const {value: masked, selection} = maskitoTransform(
        {value, selection: [from, to]},
        options,
    );

    return {value: masked, selection: [selection[0], selection[1]]};
}

/**
 * Every value through one options object, as a form does when it formats a column: the
 * number mask's initialization-only preprocessor runs on the first value only.
 */
export function transformEach(spec: MaskSpec, values: string[]): string[] {
    const options = optionsOf(spec);

    checkStrings(values, 'values');

    return values.map((value) => maskitoTransform(value, options));
}

export function parseNumber(value: string, params: NumberParams): number {
    checkNumberParams(params);

    return maskitoParseNumber(value, {...params, bigint: false});
}

export function parseNumberBigint(value: string, params: NumberParams): bigint | null {
    checkNumberParams(params);

    return maskitoParseNumber(value, {...params, bigint: true});
}

export function stringifyNumber(
    value: bigint | number | null,
    params: NumberParams,
): string {
    checkNumberParams(params);

    if (value !== null && typeof value !== 'number' && typeof value !== 'bigint') {
        throw new TypeError('value must be a number, a bigint or null');
    }

    return maskitoStringifyNumber(value, params);
}

export function parseDate(value: string, params: DateParams): Date | null {
    checkDateParams(params);

    return maskitoParseDate(value, params);
}

export function stringifyDate(date: Date, params: DateParams): string {
    checkDateParams(params);
    checkDate(date, 'date');

    return maskitoStringifyDate(date, params);
}

export function parseTime(value: string, params: TimeParams): number {
    checkTimeParams(params);

    return maskitoParseTime(value, params);
}

export function stringifyTime(milliseconds: number, params: TimeParams): string {
    checkTimeParams(params);

    if (typeof milliseconds !== 'number') {
        throw new TypeError('milliseconds must be a number');
    }

    return maskitoStringifyTime(milliseconds, params);
}

export function parseDateTime(value: string, params: DateTimeParams): Date | null {
    checkDateTimeParams(params);

    return maskitoParseDateTime(value, params);
}

export function stringifyDateTime(date: Date, params: DateTimeParams): string {
    checkDateTimeParams(params);
    checkDate(date, 'date');

    return maskitoStringifyDateTime(date, params);
}

function optionsOf(spec: MaskSpec): MaskitoOptions {
    if (!isPlainObject(spec)) {
        throw new TypeError('spec must be an object');
    }

    checkKeys(spec, ['kind', 'params'], 'spec');

    switch (spec.kind) {
        case 'date':
            checkDateParams(spec.params);

            return maskitoDate(spec.params);
        case 'dateRange':
            checkDateRangeParams(spec.params);

            return maskitoDateRange(spec.params);
        case 'dateTime':
            checkDateTimeParams(spec.params);

            return maskitoDateTime(spec.params);
        case 'number':
            checkNumberParams(spec.params);

            return maskitoNumber(spec.params);
        case 'pattern':
            checkPatternParams(spec.params);

            return patternOptions(spec.params);
        case 'time':
            checkTimeParams(spec.params);

            return maskitoTime(spec.params);
        default:
            throw new TypeError('spec.kind is not a known mask');
    }
}

function patternOptions({
    mask,
    overwriteMode = 'shift',
    prefix = '',
    postfix = '',
}: PatternParams): MaskitoOptions {
    const toRegExp = ({source, flags = ''}: RegexSpec): RegExp => new RegExp(source, flags);

    return {
        mask: Array.isArray(mask)
            ? mask.map((item) => (typeof item === 'string' ? item : toRegExp(item)))
            : toRegExp(mask),
        overwriteMode,
        postprocessors: [
            maskitoPrefixPostprocessorGenerator(prefix),
            maskitoPostfixPostprocessorGenerator(postfix),
        ],
    };
}

/* Checks: each one throws for a value outside the domain written at the top of this file. */

type Check = (value: unknown, name: string) => void;

const STRING: Check = (value, name) => {
    if (typeof value !== 'string') {
        throw new TypeError(`${name} must be a string`);
    }
};

const NUMBER: Check = (value, name) => {
    if (typeof value !== 'number') {
        throw new TypeError(`${name} must be a number`);
    }
};

const BOUND: Check = (value, name) => {
    if (typeof value !== 'number' && typeof value !== 'bigint') {
        throw new TypeError(`${name} must be a number or a bigint`);
    }
};

const DATE: Check = (value, name) => checkDate(value, name);

const STRINGS: Check = (value, name) => checkStrings(value, name);

const PAIR: Check = (value, name) => {
    checkStrings(value, name);

    if ((value as string[]).length !== 2) {
        throw new TypeError(`${name} must hold two strings`);
    }
};

const oneOf =
    (allowed: readonly string[]): Check =>
    (value, name) => {
        if (typeof value !== 'string' || !allowed.includes(value)) {
            throw new TypeError(`${name} must be one of ${allowed.join(', ')}`);
        }
    };

const fields =
    (spec: Record<string, Check>): Check =>
    (value, name) => {
        if (!isPlainObject(value)) {
            throw new TypeError(`${name} must be an object`);
        }

        checkKeys(value, Object.keys(spec), name);

        for (const [key, check] of Object.entries(spec)) {
            if (value[key] !== undefined) {
                check(value[key], `${name}.${key}`);
            }
        }
    };

const DATE_MODES = [
    'dd/mm',
    'dd/mm/yyyy',
    'mm/dd',
    'mm/dd/yyyy',
    'mm/yy',
    'mm/yyyy',
    'yyyy',
    'yyyy/mm',
    'yyyy/mm/dd',
] as const;

const TIME_MODES = [
    'HH AA',
    'HH:MM AA',
    'HH:MM:SS AA',
    'HH:MM:SS.MSS AA',
    'HH:MM:SS.MSS',
    'HH:MM:SS',
    'HH:MM',
    'HH',
    'MM:SS.MSS',
    'MM:SS',
    'SS.MSS',
] as const;

const TIME_SEGMENTS = fields({
    hours: NUMBER,
    minutes: NUMBER,
    seconds: NUMBER,
    milliseconds: NUMBER,
});

const DATE_SEGMENTS = fields({day: NUMBER, month: NUMBER, year: NUMBER});

const NUMBER_PARAMS = fields({
    min: BOUND,
    max: BOUND,
    decimalSeparator: STRING,
    decimalPseudoSeparators: STRINGS,
    thousandSeparator: STRING,
    prefix: STRING,
    postfix: STRING,
    minusSign: STRING,
    minusPseudoSigns: STRINGS,
    maximumFractionDigits: NUMBER,
    minimumFractionDigits: NUMBER,
    negativePattern: oneOf(['minusFirst', 'prefixFirst']),
});

const DATE_PARAMS = fields({
    mode: oneOf(DATE_MODES),
    separator: STRING,
    min: DATE,
    max: DATE,
});

const TIME_PARAMS = fields({
    mode: oneOf(TIME_MODES),
    separators: STRINGS,
    dayPeriod: PAIR,
    timeSegmentMaxValues: TIME_SEGMENTS,
    timeSegmentMinValues: TIME_SEGMENTS,
    step: NUMBER,
    prefix: STRING,
    postfix: STRING,
});

const DATE_TIME_PARAMS = fields({
    dateMode: oneOf(DATE_MODES),
    timeMode: oneOf(TIME_MODES),
    dateSeparator: STRING,
    timeSeparators: STRINGS,
    dateTimeSeparator: STRING,
    dayPeriod: PAIR,
    timeStep: NUMBER,
    min: DATE,
    max: DATE,
});

const DATE_RANGE_PARAMS = fields({
    mode: oneOf(DATE_MODES),
    dateSeparator: STRING,
    rangeSeparator: STRING,
    min: DATE,
    max: DATE,
    minLength: DATE_SEGMENTS,
    maxLength: DATE_SEGMENTS,
});

const REGEX: Check = (value, name) => {
    fields({source: STRING, flags: STRING})(value, name);

    const {source, flags = ''} = value as RegexSpec;

    if (source === undefined) {
        throw new TypeError(`${name}.source is required`);
    }

    if (!/^(?!.*(.).*\1)[gimsy]*$/.test(flags)) {
        throw new TypeError(`${name}.flags must be distinct flags of gimsy`);
    }
};

const MASK: Check = (value, name) => {
    if (!Array.isArray(value)) {
        REGEX(value, name);

        return;
    }

    value.forEach((item: unknown, i) => {
        if (typeof item !== 'string') {
            REGEX(item, `${name}[${i}]`);
        }
    });
};

const PATTERN_PARAMS = fields({
    mask: MASK,
    overwriteMode: oneOf(['replace', 'shift']),
    prefix: STRING,
    postfix: STRING,
});

function checkNumberParams(params: unknown): void {
    NUMBER_PARAMS(params, 'params');
}

function checkDateParams(params: unknown): void {
    required(params, 'mode');
    DATE_PARAMS(params, 'params');
}

function checkTimeParams(params: unknown): void {
    required(params, 'mode');
    TIME_PARAMS(params, 'params');
}

function checkDateTimeParams(params: unknown): void {
    required(params, 'dateMode');
    DATE_TIME_PARAMS(params, 'params');
}

function checkDateRangeParams(params: unknown): void {
    required(params, 'mode');
    DATE_RANGE_PARAMS(params, 'params');
}

function checkPatternParams(params: unknown): void {
    required(params, 'mask');
    PATTERN_PARAMS(params, 'params');
}

function required(params: unknown, key: string): void {
    if (isPlainObject(params) && params[key] === undefined) {
        throw new TypeError(`params.${key} is required`);
    }
}

function checkDate(value: unknown, name: string): void {
    if (!(value instanceof Date)) {
        throw new TypeError(`${name} must be a Date`);
    }
}

function checkStrings(value: unknown, name: string): void {
    if (!Array.isArray(value) || value.some((item) => typeof item !== 'string')) {
        throw new TypeError(`${name} must be an array of strings`);
    }
}

function checkSelection(value: string, from: number, to: number): void {
    STRING(value, 'value');

    for (const [name, position] of [
        ['from', from],
        ['to', to],
    ] as const) {
        if (!Number.isInteger(position) || Object.is(position, -0)) {
            throw new RangeError(`${name} must be an integer`);
        }
    }

    if (from < 0 || from > to || to > value.length) {
        throw new RangeError('selection must satisfy 0 <= from <= to <= value.length');
    }
}

function checkKeys(value: Record<string, unknown>, allowed: string[], name: string): void {
    for (const key of Object.keys(value)) {
        if (!allowed.includes(key)) {
            throw new TypeError(`${name}.${key} is not supported`);
        }

        if (value[key] === null) {
            throw new TypeError(`${name}.${key} must not be null`);
        }
    }
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
    return (
        typeof value === 'object' &&
        value !== null &&
        !Array.isArray(value) &&
        !(value instanceof Date)
    );
}
