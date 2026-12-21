//! 数值口径统一出口（差异清单 D2/D3/D9）
//!
//! * 判定一律用原始 f64；输出层才 `r4()` / `r3()`。
//! * 舍入走 Rust 的 `{:.n}` 格式化（对二进制真值做 half-even，与 Python `round` 一致），
//!   而不是 `f64::round()`（half-away-from-zero，会在 0.46825 这类 tie 上差 1 ulp）。
//! * 负零统一规范为 `+0.0`（否则 serde_json 会输出 `-0.0`，与基准 `0.0` 不符）。

/// half-even 舍入到 `digits` 位小数，并把 `-0.0` 规范成 `0.0`
pub fn round_half_even(x: f64, digits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let s = format!("{:.*}", digits, x);
    let v: f64 = s.parse().unwrap_or(x);
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

/// 输出层：r 保留 4 位
pub fn r4(x: f64) -> f64 {
    round_half_even(x, 4)
}

/// 输出层：S_QY 保留 3 位
pub fn r3(x: f64) -> f64 {
    round_half_even(x, 3)
}

/// Python `repr(float)` 风格：整数值补 `.0`（`1.0` 而非 `1`，`0.0` 而非 `0`）
pub fn fmt_py(x: f64) -> String {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{:.1}", x)
    } else {
        format!("{}", x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_even_matches_python() {
        assert_eq!(round_half_even(0.46825, 4), 0.4682); // Python round(0.46825,4)=0.4682
        assert_eq!(round_half_even(0.46835, 4), 0.4683); // Python round(0.46835,4)=0.4683
        assert_eq!(r4(0.8181818181818182), 0.8182);
        assert_eq!(r4(1.0 / 3.0), 0.3333);
        assert_eq!(r3(0.45054), 0.451);
    }

    #[test]
    fn negative_zero_is_normalized() {
        let z = r4(-0.0);
        assert_eq!(z.to_string(), "0");
        assert!(z.is_sign_positive());
        assert_eq!(r4(-0.00001), 0.0);
        assert!(r4(-0.00001).is_sign_positive());
        // 4 位以内保留符号
        assert_eq!(r4(-0.25), -0.25);
    }

    #[test]
    fn py_float_style() {
        assert_eq!(fmt_py(0.0), "0.0");
        assert_eq!(fmt_py(1.0), "1.0");
        assert_eq!(fmt_py(0.6), "0.6");
        assert_eq!(fmt_py(0.1333), "0.1333");
        assert_eq!(fmt_py(-0.25), "-0.25");
    }
}
