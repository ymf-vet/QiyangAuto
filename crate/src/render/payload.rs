//! payload 输出：判级结果 → JSON（字段序与回归基准 `payload_*.json` 一致）
//!
//! 差异清单 D5：运行时不输出 `_expect` / `_verdict`；`verdict()` 由 `Computed` 单独提供。

use crate::core::decide::Computed;

/// 2 空格缩进的 pretty JSON（serde_json 与 Python `json.dumps(indent=2)` 同形）
pub fn to_pretty(computed: &Computed) -> String {
    serde_json::to_string_pretty(computed).expect("payload 序列化失败")
}

/// 紧凑 JSON
pub fn to_compact(computed: &Computed) -> String {
    serde_json::to_string(computed).expect("payload 序列化失败")
}
