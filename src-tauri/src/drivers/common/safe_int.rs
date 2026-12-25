use serde::{Serialize, Serializer};
use serde_json::Value as JsonValue;
use std::borrow::Cow;

/// Largest integer that round-trips exactly through a JavaScript `number`
/// (IEEE 754 double). Equal to `Number.MAX_SAFE_INTEGER` (`2^53 - 1`).
pub const JS_MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Mirror of [`JS_MAX_SAFE_INTEGER`] for unsigned values.
pub const JS_MAX_SAFE_UINT: u64 = 9_007_199_254_740_991;

/// Serialize an `i64` as a JSON number when it fits in JavaScript's safe
/// integer range, and as a JSON string otherwise.
///
/// The frontend uses the standard `JSON.parse`, which loses precision for
/// integers outside ±(2^53 - 1). Returning a string for out-of-range values
/// keeps the exact decimal representation intact while leaving small ids,
/// counts and timestamps as ordinary numbers.
#[inline]
pub fn i64_to_json(value: i64) -> JsonValue {
    if value > JS_MAX_SAFE_INTEGER || value < -JS_MAX_SAFE_INTEGER {
        JsonValue::String(value.to_string())
    } else {
        JsonValue::from(value)
    }
}

/// Serialize a `u64` as a JSON number when it fits in JavaScript's safe
/// integer range, and as a JSON string otherwise. See [`i64_to_json`].
#[inline]
pub fn u64_to_json(value: u64) -> JsonValue {
    if value > JS_MAX_SAFE_UINT {
        JsonValue::String(value.to_string())
    } else {
        JsonValue::from(value)
    }
}

fn holds_unsafe_int(value: &JsonValue) -> bool {
    match value {
        JsonValue::Number(number) => {
            number.as_u64().is_some_and(|n| n > JS_MAX_SAFE_UINT)
                || number.as_i64().is_some_and(|n| n < -JS_MAX_SAFE_INTEGER)
        }
        JsonValue::Array(items) => items.iter().any(holds_unsafe_int),
        JsonValue::Object(entries) => entries.values().any(holds_unsafe_int),
        _ => false,
    }
}

/// Serializes result rows for the frontend. A JSON document that holds an
/// integer JavaScript would round goes as its text, see [`i64_to_json`].
pub fn serialize_rows<S: Serializer>(
    rows: &[Vec<JsonValue>],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    struct Row<'a>(&'a [JsonValue]);
    impl Serialize for Row<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(self.0.iter().map(|cell| match cell {
                JsonValue::Object(_) | JsonValue::Array(_) if holds_unsafe_int(cell) => {
                    Cow::Owned(JsonValue::String(cell.to_string()))
                }
                _ => Cow::Borrowed(cell),
            }))
        }
    }
    serializer.collect_seq(rows.iter().map(|row| Row(row)))
}

/// Parse a JSON-string value back into an `i64` *only* when it represents an
/// integer outside JavaScript's safe range — that is, when it matches the
/// shape of a value emitted by [`i64_to_json`] / [`u64_to_json`].
///
/// This is the write-back counterpart used by the row editor: large bigints
/// arrive from the UI as JSON strings (because that's the only lossless
/// way to send them through `JSON.parse`), and need to be bound as native
/// integers when the underlying column is BIGINT/INTEGER.
///
/// The heuristic deliberately ignores small numeric strings (under 2^53)
/// because those round-trip as regular JSON numbers; treating them as ints
/// would silently coerce text like `"42"` typed into a VARCHAR column. Digits
/// that would not read back the same (a leading zero or plus sign) are text.
#[inline]
pub fn parse_unsafe_bigint_string(s: &str) -> Option<i64> {
    let parsed: i64 = s.parse().ok()?;
    if (parsed > JS_MAX_SAFE_INTEGER || parsed < -JS_MAX_SAFE_INTEGER) && parsed.to_string() == s {
        Some(parsed)
    } else {
        None
    }
}

// Preserve the shortest f32 decimal instead of widening its binary approximation.
pub(crate) fn float4_to_json_f64(v: f32) -> Option<f64> {
    v.to_string().parse::<f64>().ok().map(|decimal| {
        // Avoid double rounding when the decimal lands on an f32 midpoint.
        if decimal as f32 == v {
            decimal
        } else {
            f64::from(v)
        }
    })
}
