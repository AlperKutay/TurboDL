//! Doubles written as JavaScript's `JSON.stringify` writes them, for the API's clients: a whole number goes out as
//! `7`, where serde writes `7.0`. Everything else keeps serde_json's own text, which is mostly JS's (`7.5`, `1e-7`,
//! `1e+21`). Two gaps are left, same values in other words, and no speed or duration meets them:
//! - whole numbers from 2^64 to 1e21: serde `1.8446744073709552e+19`, JS `18446744073709552000` (see `number`);
//! - 1e-6 ≤ |n| < 1e-5: serde_json writes plain digits only from 1e-5 (`1e-6`, `1.5e-6`), JS from 1e-6 (`0.000001`).

use serde::Serializer;

/// 2^64: no wider integer goes into serde_json's `Value`.
const TWO_TO_64: f64 = 18_446_744_073_709_551_616.0;

/// For `#[serde(serialize_with = "...")]` on an `f64`.
pub fn plain<S: Serializer>(value: &f64, s: S) -> Result<S::Ok, S::Error> {
    number(*value, s)
}

/// For `#[serde(serialize_with = "...")]` on an `Option<f64>`.
pub fn option<S: Serializer>(value: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(n) => number(*n, s),
        None => s.serialize_none(),
    }
}

/// A whole finite number as JS writes it: the shortest digits that read back as it, then zeros, which is what Rust's
/// `Display` writes (`2^60` is `1152921504606847000`, not its exact value), and `-0` as `0`. Only what an i64 or a
/// u64 holds: serde_json's `Value` takes no wider integer, so from 2^64 (where JS writes digits up to 1e21) serde's
/// `7.378697629483821e+19` stays; no speed or duration comes near.
fn number<S: Serializer>(n: f64, s: S) -> Result<S::Ok, S::Error> {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < TWO_TO_64 {
        let digits = n.to_string();
        if let Ok(whole) = digits.parse::<i64>() {
            return s.serialize_i64(whole);
        }
        if let Ok(whole) = digits.parse::<u64>() {
            return s.serialize_u64(whole);
        }
    }
    s.serialize_f64(n)
}
