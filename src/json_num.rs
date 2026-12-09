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
//! part that fits `i64` or `u64` as an integer, and everything downstream —
//! derived structs, `Value::as_i64`, the MCP tools' argument helpers — sees an
//! integer. The entry points are `server::JsonObject` (every request body),
//! the MCP endpoint's `params`, and the file imports that parse to a `Value`.
//!
//! A float that is not whole, or is whole and too large for any integer type,
//! is left alone, so the field that wanted an integer still refuses it.

use serde_json::{Number, Value};

/// 2^63: the first whole float past `i64::MAX`. (`i64::MAX as f64` rounds up to
/// exactly this, which is why the bounds are written as powers of two.)
const TWO_63: f64 = 9_223_372_036_854_775_808.0;
/// 2^64: the first whole float past `u64::MAX`.
const TWO_64: f64 = 18_446_744_073_709_551_616.0;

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

/// The integer a float stands for, when it has no fractional part and fits.
fn whole(f: f64) -> Option<Number> {
    if !f.is_finite() || f.fract() != 0.0 {
        return None;
    }
    if (-TWO_63..TWO_63).contains(&f) {
        // `-0.0` lands here and becomes `0`.
        return Some(Number::from(f as i64));
    }
    if (0.0..TWO_64).contains(&f) {
        return Some(Number::from(f as u64));
    }
    None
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
            "a": 5.0, "b": -1478.0, "c": [1.0, 2.5, {"d": 9_007_199_254_740_993.0}],
            "e": "7.0", "f": 3, "g": -0.0, "h": 1.7e9, "i": 1.2e19,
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
        assert!(v["i"].is_u64(), "beyond i64, inside u64");
    }

    #[test]
    fn what_no_integer_can_hold_is_left_for_the_field_to_refuse() {
        for f in [1.3328047399237698e32, -1e19, f64::MAX] {
            let mut v = json!({ "n": f });
            assert!(!normalise_whole_numbers(&mut v), "{f}");
            assert!(v["n"].is_f64(), "{f}");
        }
        let mut v = json!({ "n": 1, "s": "x", "b": true, "z": null });
        assert!(!normalise_whole_numbers(&mut v), "nothing to change");
    }

    #[test]
    fn the_bounds_are_exact() {
        // i64::MIN is exactly representable; 2^63 is the first float past i64::MAX.
        assert_eq!(whole(-TWO_63), Some(Number::from(i64::MIN)));
        assert_eq!(whole(TWO_63), Some(Number::from(1u64 << 63)));
        assert_eq!(whole(TWO_64), None);
        assert_eq!(whole(f64::NAN), None);
        assert_eq!(whole(f64::INFINITY), None);
    }
}
