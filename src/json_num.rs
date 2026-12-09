//! Whole numbers that arrive written as floats.
//!
//! JavaScript has one number type, and a value that went through arithmetic
//! or a `parseFloat` can be serialised as `5.0` or `1.7e9` by some encoders.
//! JSON Schema's `integer` accepts every number with no fractional part, so
//! `{"chain_id": 4.0}` is valid against the spec — but serde refuses a float
//! for an `i64`, and the request died with a 422 (#119).
//!
//! Rather than a `deserialize_with` on each of the hundreds of integer fields
//! (and on the next one somebody adds), the JSON is normalised once where it
//! enters: [`normalise_whole_numbers`] rewrites every float with no fractional
//! part and at most [`MAX_EXACT`] in size as an integer, and everything downstream —
//! derived structs, `Value::as_i64`, the MCP tools' argument helpers — sees an
//! integer. The entry points are `server::JsonObject` (every request body),
//! the MCP endpoint's `params`, and the file imports that parse to a `Value`.
//!
//! A float that is not whole, or is larger than [`MAX_EXACT`], is left alone,
//! so the field that wanted an integer still refuses it (a 400 naming it).

use serde_json::{Number, Value};

/// 2^53 − 1, JavaScript's `Number.MAX_SAFE_INTEGER`: past it a float no longer
/// holds every whole number, so it cannot say which integer was sent.
//
// The first version converted anything that fit i64 or u64, and Schemathesis
// (tapedeck-fuzz #23) sent `-9223372036854775809`: an integer literal one
// below i64::MIN, which serde_json can only hold as a float, and that float
// rounds to exactly -2^63. It became i64::MIN and was stored — a source's poll
// interval, a record's purchase date — where the plain i64 field had refused
// it. A JavaScript client cannot write a larger whole number exactly anyway.
pub const MAX_EXACT: f64 = 9_007_199_254_740_991.0;

/// Rewrite, in place, every whole-numbered float in `v` as an integer.
/// Returns whether anything changed.
pub fn normalise_whole_numbers(v: &mut Value) -> bool {
    match v {
        Value::Number(n) => match n.as_f64().filter(|_| n.is_f64()).and_then(whole) {
            Some(w) => {
                *n = w;
                true
            }
            None => false,
        },
        Value::Array(items) => {
            items.iter_mut().fold(false, |changed, x| normalise_whole_numbers(x) | changed)
        }
        Value::Object(map) => {
            map.values_mut().fold(false, |changed, x| normalise_whole_numbers(x) | changed)
        }
        _ => false,
    }
}

/// The integer a float stands for, when it has no fractional part and no
/// rounding can have made it.
fn whole(f: f64) -> Option<Number> {
    if !f.is_finite() || f.fract() != 0.0 || f.abs() > MAX_EXACT {
        return None;
    }
    // `-0.0` becomes `0`.
    Some(Number::from(f as i64))
}

/// The range of an integer type serde names in an error (`u8`, `i64`, …).
pub fn integer_range(rust_type: &str) -> Option<(&'static str, &'static str)> {
    Some(match rust_type {
        "u8" => ("0", "255"),
        "u16" => ("0", "65535"),
        "u32" => ("0", "4294967295"),
        "u64" | "usize" => ("0", "18446744073709551615"),
        "i8" => ("-128", "127"),
        "i16" => ("-32768", "32767"),
        "i32" => ("-2147483648", "2147483647"),
        "i64" | "isize" => ("-9223372036854775808", "9223372036854775807"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn whole_floats_become_integers_everywhere_in_the_tree() {
        let mut v = json!({
            "a": 5.0, "b": -1478.0, "c": [1.0, 2.5, {"d": 9_007_199_254_740_991.0}],
            "e": "7.0", "f": 3, "g": -0.0, "h": 1.7e9,
        });
        assert!(normalise_whole_numbers(&mut v));
        assert_eq!(v["a"], json!(5));
        assert!(v["a"].is_i64());
        assert_eq!(v["b"], json!(-1478));
        assert_eq!(v["c"][0], json!(1));
        assert!(v["c"][1].is_f64(), "2.5 is not whole and stays a float");
        assert!(v["c"][2]["d"].is_i64());
        assert_eq!(v["e"], json!("7.0"), "strings are not numbers");
        assert_eq!(v["g"], json!(0));
        assert_eq!(v["h"], json!(1_700_000_000));
    }

    #[test]
    fn what_no_integer_can_hold_is_left_for_the_field_to_refuse() {
        for f in [1.3328047399237698e32, -1e19, 1.2e19, f64::MAX] {
            let mut v = json!({ "n": f });
            assert!(!normalise_whole_numbers(&mut v), "{f}");
            assert!(v["n"].is_f64(), "{f}");
        }
        let mut v = json!({ "n": 1, "s": "x", "b": true, "z": null });
        assert!(!normalise_whole_numbers(&mut v), "nothing to change");
    }

    #[test]
    fn the_bounds_are_exact() {
        assert_eq!(whole(MAX_EXACT), Some(Number::from(9_007_199_254_740_991i64)));
        assert_eq!(whole(-MAX_EXACT), Some(Number::from(-9_007_199_254_740_991i64)));
        assert_eq!(whole(MAX_EXACT + 1.0), None, "2^53 may be 2^53 + 1 rounded");
        assert_eq!(whole(f64::NAN), None);
        assert_eq!(whole(f64::INFINITY), None);
    }

    /// tapedeck-fuzz #23: an integer literal outside i64 that serde_json can
    /// only hold as a float must not come out as i64::MIN or i64::MAX.
    #[test]
    fn an_integer_too_large_for_i64_is_not_rounded_into_it() {
        for text in ["-9223372036854775809", "9223372036854775808.0", "18446744073709551616"] {
            let mut v: Value = serde_json::from_str(&format!("{{\"n\": {text}}}")).unwrap();
            normalise_whole_numbers(&mut v);
            assert!(v["n"].as_i64().is_none(), "{text} became {}", v["n"]);
        }
    }
}
