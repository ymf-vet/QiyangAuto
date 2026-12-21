//! 趋势预升（§7.5 / D.4.2，纯函数）
//!
//! 参考实现里趋势预升是输入布尔 `trend_uplift`（差异清单 §3-7）；
//! 这里补真实外推：同点最近 60 min 窗口线性外推 1 h，点数不足不做外推、标 `Insufficient`。

use crate::contract::{IssueRule, ObjKind};
use crate::core::theory as T;

/// 线性外推结果
#[derive(Debug, Clone, PartialEq)]
pub enum Trend {
    /// 窗口点数不足 / 时间跨度为零：不做外推，不伪造趋势
    Insufficient { points: usize },
    Forecast {
        /// 外推目标时刻的预测值
        value: f64,
        /// 斜率（每小时变化量）
        slope_per_h: f64,
    },
}

/// 对 `(ts_ms, value)` 序列做最小二乘线性拟合，并外推 `horizon_ms`。
/// `min_points` 为最少点数（建议 3：两点只能连线，无法识别噪声）。
pub fn linear_extrapolate(points: &[(i64, f64)], horizon_ms: i64, min_points: usize) -> Trend {
    if points.len() < min_points.max(2) {
        return Trend::Insufficient { points: points.len() };
    }
    let t_last = points.iter().map(|&(t, _)| t).max().unwrap();
    // 以小时为单位、以最后时刻为原点，数值更稳
    let xs: Vec<f64> = points.iter().map(|&(t, _)| (t - t_last) as f64 / 3_600_000.0).collect();
    let ys: Vec<f64> = points.iter().map(|&(_, v)| v).collect();
    let n = xs.len() as f64;
    let xbar = xs.iter().sum::<f64>() / n;
    let ybar = ys.iter().sum::<f64>() / n;
    let sxx: f64 = xs.iter().map(|x| (x - xbar).powi(2)).sum();
    if sxx <= f64::EPSILON {
        return Trend::Insufficient { points: points.len() };
    }
    let sxy: f64 = xs.iter().zip(&ys).map(|(x, y)| (x - xbar) * (y - ybar)).sum();
    let slope = sxy / sxx;
    let intercept = ybar - slope * xbar;
    let h = horizon_ms as f64 / 3_600_000.0;
    Trend::Forecast { value: intercept + slope * h, slope_per_h: slope }
}

/// 由外推结果生成趋势预升规则：预测 1 h 后越级（预测计算级 > 当前发布级）才出规则。
/// 返回 `None` 表示不越级或数据不足（不伪造）。
pub fn trend_uplift_rule(
    trend: &Trend,
    kind: ObjKind,
    tau: f64,
    dc: f64,
    current_level_issued: u8,
) -> Option<IssueRule> {
    let Trend::Forecast { value, .. } = trend else {
        return None;
    };
    let r = match kind {
        ObjKind::Down => T::ratio(*value, tau, dc, T::Side::Upper),
        ObjKind::Up | ObjKind::DownLow => T::ratio(*value, tau, dc, T::Side::Lower),
        ObjKind::Band => return None, // B 型带双侧的趋势预升待契约补双侧阈值语义
    };
    let forecast_level = T::level(r);
    if forecast_level > current_level_issued {
        Some(IssueRule {
            rule_id: "D.4.2-trend-uplift".to_string(),
            reason: "1h外推越级".to_string(),
            evidence: "forecast".to_string(),
            delta: 1,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    #[test]
    fn rising_series_forecasts_uplift() {
        // 60 分钟窗口内 M-HSI 72.5 → 75.0 → 77.5（每 20 min +2.5 → 7.5/h）
        let pts = [(0, 72.5), (20 * MIN, 75.0), (40 * MIN, 77.5)];
        let tr = linear_extrapolate(&pts, 60 * MIN, 3);
        let Trend::Forecast { value, slope_per_h } = tr else { panic!("expect forecast") };
        assert!((slope_per_h - 7.5).abs() < 1e-9);
        assert!((value - 85.0).abs() < 1e-9); // 77.5 + 7.5
        // 当前 ▲2（level 2），外推 r=(85-72)/10=1.3 → ■3 → 越级
        let rule = trend_uplift_rule(&tr, ObjKind::Down, 72.0, 10.0, 2).unwrap();
        assert_eq!(rule.rule_id, "D.4.2-trend-uplift");
        assert_eq!(rule.delta, 1);
        // 当前已是 ■3 → 不再上调
        assert!(trend_uplift_rule(&tr, ObjKind::Down, 72.0, 10.0, 3).is_none());
    }

    #[test]
    fn flat_series_no_uplift() {
        let pts = [(0, 70.0), (20 * MIN, 70.0), (40 * MIN, 70.0)];
        let tr = linear_extrapolate(&pts, 60 * MIN, 3);
        assert!(trend_uplift_rule(&tr, ObjKind::Down, 72.0, 10.0, 2).is_none());
    }

    #[test]
    fn insufficient_points_no_fabrication() {
        let tr = linear_extrapolate(&[(0, 70.0), (MIN, 75.0)], 60 * MIN, 3);
        assert_eq!(tr, Trend::Insufficient { points: 2 });
        assert!(trend_uplift_rule(&tr, ObjKind::Down, 72.0, 10.0, 2).is_none());
        // 同刻多点 → 时间跨度为零 → 不足
        let tr2 = linear_extrapolate(&[(0, 70.0), (0, 71.0), (0, 72.0)], 60 * MIN, 3);
        assert!(matches!(tr2, Trend::Insufficient { .. }));
    }
}
