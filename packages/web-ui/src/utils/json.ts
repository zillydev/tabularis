/**
 * Utility functions for handling JSON data types in MySQL, PostgreSQL, and SQLite.
 */

import {jsonNumberFitsInferredType} from './jsonImportNumbers';

const JSON_TYPES = ['JSON', 'JSONB'];

/**
 * Returns true if the column data type is a JSON/JSONB type.
 */
export function isJsonColumn(dataType: string): boolean {
    if (!dataType) return false;
    return JSON_TYPES.includes(dataType.toUpperCase());
}

/**
 * Returns true if the column is a PostgreSQL hstore column. The backend
 * unfolds information_schema's generic "USER-DEFINED" to the real catalog
 * type name (udt_name), so hstore columns report their data_type as "hstore".
 */
export function isHstoreColumn(dataType?: string | null): boolean {
    return dataType?.toLowerCase() === 'hstore';
}

const STRING_OR_NUMBER = /"(?:[^"\\]|\\.)*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g;

/**
 * Parses valid JSON with the numbers JavaScript would round as text, in the
 * form `quoted` gives them.
 */
function parseWithExactNumbers(
    text: string,
    quoted: (digits: string) => string,
): {value: unknown; isExact: boolean} {
    JSON.parse(text);
    let isExact = true;
    const marked = text.replace(STRING_OR_NUMBER, (token) => {
        if (token.startsWith('"') || jsonNumberFitsInferredType(token, 'REAL')) return token;
        isExact = false;
        return JSON.stringify(quoted(token));
    });
    return {value: JSON.parse(marked), isExact};
}

/** Re-indents valid JSON and keeps the digits of every number. */
export function reformatJson(text: string, indent = 0): string {
    // Marks the numbers with something no string in the document holds.
    const plain = JSON.stringify(JSON.parse(text));
    let mark = '#';
    while (plain.includes(mark)) mark += '#';
    const {value} = parseWithExactNumbers(text, (digits) => mark + digits);
    const marked = new RegExp(`"${mark}([^"]*)"`, 'g');
    return JSON.stringify(value, null, indent).replace(marked, '$1');
}

/**
 * Parses JSON for a view that shows it. When a number does not fit into a
 * JavaScript number, `isExact` is false and it is shown as text, so the value
 * must not be written back.
 */
export function parseJsonForDisplay(text: string): {value: unknown; isExact: boolean} {
    return parseWithExactNumbers(text, (digits) => digits);
}

/**
 * Serializes a value for display in a JSON editor.
 * Objects/arrays are pretty-printed; primitives and strings are returned as-is.
 */
export function formatJsonForEditor(value: unknown): string {
    if (value === null || value === undefined) return '';
    if (typeof value === 'object') {
        try {
            return JSON.stringify(value, null, 2);
        } catch {
            return String(value);
        }
    }
    if (typeof value === 'string') {
        try {
            return reformatJson(value, 2);
        } catch {
            return value;
        }
    }
    return String(value);
}

/**
 * Validates a JSON string. Returns null if valid, or an error message if invalid.
 */
export function validateJson(text: string): string | null {
    if (text.trim() === '') return null;
    try {
        JSON.parse(text);
        return null;
    } catch (e) {
        return e instanceof SyntaxError ? e.message : 'Invalid JSON';
    }
}

/**
 * Parses a JSON editor value back to a structured value for submission.
 * Returns the parsed object/array/primitive, or the raw string if parsing fails.
 * JSON with a number JavaScript would round stays text, which databases read.
 */
export function parseJsonEditorValue(text: string): unknown {
    if (text.trim() === '') return null;
    try {
        const {value, isExact} = parseJsonForDisplay(text);
        return isExact ? value : reformatJson(text);
    } catch {
        return text;
    }
}

/**
 * Returns true if the driver already handed us decoded JSON (an object or
 * array) rather than a string. Values cross the Tauri bridge as JSON, so
 * dates and BLOBs arrive as strings — an object here can only have come from
 * a JSON/JSONB (or array) column, regardless of whether column type metadata
 * was available.
 */
export function isStructuredValue(value: unknown): boolean {
    return typeof value === 'object' && value !== null;
}

/**
 * Heuristic detector: returns true if `value` is a string that parses as a
 * JSON object or array. Scalars (numbers, booleans, null, quoted strings)
 * are intentionally rejected — only structured JSON triggers JSON-cell
 * affordances in non-typed columns.
 */
export function isJsonContent(value: unknown): boolean {
    if (typeof value !== 'string') return false;
    const trimmed = value.trim();
    if (!trimmed) return false;
    const first = trimmed[0];
    if (first !== '{' && first !== '[') return false;
    try {
        JSON.parse(trimmed);
        return true;
    } catch {
        return false;
    }
}
