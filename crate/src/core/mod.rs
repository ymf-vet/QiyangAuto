//! core：纯函数层（无 I/O、不读时钟、不随机，B1）
//!
//! 与 `state`（有状态）严格分层（§7.4）：core 管单帧判级，state 管跨帧生命周期。

pub mod decide;
pub mod derive;
pub mod device_health;
pub mod guangxiang;
pub mod num;
pub mod residence;
pub mod solar;
pub mod suggest;
pub mod theory;
pub mod trend;
