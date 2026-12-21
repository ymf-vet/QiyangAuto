//! device：多协议设备 driver（§7.6）
//!
//! 纯 std、零第三方依赖；协议帧编解码与传输分离（单测注入环回传输，不碰真硬件）：
//!
//! | 协议 | 传输 | 实现 | 典型设备 |
//! |---|---|---|---|
//! | `http` | TCP 连通性 | `TcpStream::connect_timeout` | 网络摄像头 / 智能插座 |
//! | `mqtt` | TCP 握手 | `MqttClient::connect` + DISCONNECT | 多节点采集点 |
//! | `coap` | UDP | CoAP CON GET 等响应 | 低功耗节点 |
//! | `modbus_tcp` | TCP:502 | MBAP + FC03 读保持寄存器 | 网络型 PLC / 网关 |
//! | `modbus_rtu` | 串口（stty / mode 配波特率） | RTU 帧 + CRC16 + 异常码 | RS485 传感器 / 变频器 |
//! | `i2c` | Linux i2c-dev（ioctl I2C_SLAVE） | SHT31 单次测量 + CRC8 | SHT31 温湿度 |
//! | `onewire` | Linux w1-therm sysfs | `w1_slave` 文本 CRC + 温度 | DS18B20 |
//!
//! `probe` 只给「物理连通性」；`device_health`（`core::device_health`）仍是唯一健康判定纯函数。
//! 真总线读数入口是 `read_values`（`auto_env device read` CLI → `Reading` 落库）。
//!
//! `bus_addr` 约定：
//!   * `modbus_tcp`: `host:port` 或 `host:port@unit`（缺省从站号 1）
//!   * `modbus_rtu`: `/dev/ttyUSB0`（或 `COM3`）或 `port@unit`
//!   * `i2c`: `/dev/i2c-1@0x44`（缺省 0x44 = SHT31 默认地址）
//!   * `onewire`: `/sys/bus/w1/devices/28-xxxx/w1_slave` 或其所在目录

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use crate::core::device_health::{DeviceDriver, DeviceEntry, DeviceStatus};

/// 总线事务缺省超时（I/O 超时，不参与判据时钟）
const BUS_TIMEOUT: Duration = Duration::from_millis(600);

// ============================================================================
// HTTP / CoAP / MQTT 连通性探测（v0.2 已有）
// ============================================================================

pub struct HttpProbeDriver;
impl DeviceDriver for HttpProbeDriver {
    fn protocol(&self) -> &'static str {
        "http"
    }
    fn probe(&self, dev: &DeviceEntry, _eval_ts: i64) -> DeviceStatus {
        match dev.bus_addr.as_deref() {
            Some(addr) => match TcpStream::connect_timeout_host(addr, Duration::from_millis(500)) {
                Some(true) => DeviceStatus::Ok,
                _ => DeviceStatus::Suspect,
            },
            None => DeviceStatus::Suspect,
        }
    }
}

pub struct CoapProbeDriver;
impl DeviceDriver for CoapProbeDriver {
    fn protocol(&self) -> &'static str {
        "coap"
    }
    fn probe(&self, dev: &DeviceEntry, _eval_ts: i64) -> DeviceStatus {
        let Some(addr) = dev.bus_addr.as_deref() else { return DeviceStatus::Suspect };
        let addr = addr.strip_prefix("coap://").unwrap_or(addr);
        let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return DeviceStatus::Suspect };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
        // CoAP GET / 请求（CON，msg_id=1，code=0.01）
        let frame = [0x40u8, 0x01, 0x00, 0x01];
        if sock.send_to(&frame, addr).is_err() {
            return DeviceStatus::Suspect;
        }
        let mut buf = [0u8; 64];
        match sock.recv_from(&mut buf) {
            Ok((n, _)) if n >= 4 => DeviceStatus::Ok,
            _ => DeviceStatus::Suspect,
        }
    }
}

pub struct MqttProbeDriver;
impl DeviceDriver for MqttProbeDriver {
    fn protocol(&self) -> &'static str {
        "mqtt"
    }
    fn probe(&self, dev: &DeviceEntry, _eval_ts: i64) -> DeviceStatus {
        let Some(broker) = dev.bus_addr.as_deref() else { return DeviceStatus::Suspect };
        match crate::mqtt::MqttClient::connect(broker, "auto_env_probe", 10, Duration::from_millis(500)) {
            Ok(mut c) => {
                c.disconnect();
                DeviceStatus::Ok
            }
            Err(_) => DeviceStatus::Suspect,
        }
    }
}

// ============================================================================
// 地址解析辅助
// ============================================================================

/// `host:port@unit` → (`host:port`, unit)；缺省从站号 `default_unit`
pub fn split_at_unit(raw: &str, default_unit: u8) -> (String, u8) {
    match raw.rsplit_once('@') {
        Some((addr, u)) => {
            let unit = u.trim().parse::<u8>().unwrap_or(default_unit);
            (addr.to_string(), unit)
        }
        None => (raw.to_string(), default_unit),
    }
}

/// `/dev/i2c-1@0x44` → (`/dev/i2c-1`, 0x44)；缺省 0x44（SHT31 默认地址）
pub fn split_i2c_addr(raw: &str) -> (String, u8) {
    match raw.rsplit_once('@') {
        Some((path, a)) => {
            let t = a.trim();
            let addr = if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                u8::from_str_radix(hex, 16).unwrap_or(0x44)
            } else {
                t.parse::<u8>().unwrap_or(0x44)
            };
            (path.to_string(), addr)
        }
        None => (raw.to_string(), 0x44),
    }
}

// ============================================================================
// Modbus：帧编解码（纯函数）+ 传输（TCP / 串口）
// ============================================================================

/// Modbus 响应（正常寄存器值 / 从站异常码）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModbusReply {
    Registers(Vec<u16>),
    Exception(u8),
}

/// Modbus CRC16（多项式 0xA001，初值 0xFFFF；帧内低字节在前）
pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// RTU 请求帧：unit + func + addr(2) + qty(2) + CRC(2, 低字节在前)
pub fn build_modbus_rtu_request(unit: u8, func: u8, addr: u16, qty: u16) -> Vec<u8> {
    let mut f = vec![unit, func];
    f.extend_from_slice(&addr.to_be_bytes());
    f.extend_from_slice(&qty.to_be_bytes());
    let c = crc16_modbus(&f);
    f.push((c & 0xFF) as u8);
    f.push((c >> 8) as u8);
    f
}

/// TCP 请求帧（MBAP）：txid(2) + proto(2)=0 + len(2)=6 + unit + PDU
pub fn build_modbus_tcp_request(txid: u16, unit: u8, func: u8, addr: u16, qty: u16) -> Vec<u8> {
    let mut f = Vec::with_capacity(12);
    f.extend_from_slice(&txid.to_be_bytes());
    f.extend_from_slice(&[0u8, 0u8]);
    f.extend_from_slice(&6u16.to_be_bytes());
    f.push(unit);
    f.push(func);
    f.extend_from_slice(&addr.to_be_bytes());
    f.extend_from_slice(&qty.to_be_bytes());
    f
}

/// 解析 RTU 响应：先校 CRC，再分正常/异常
pub fn parse_modbus_rtu_response(resp: &[u8], want_unit: u8, want_func: u8) -> Result<ModbusReply, String> {
    if resp.len() < 5 {
        return Err(format!("modbus_rtu 响应过短（{} 字节）", resp.len()));
    }
    let n = resp.len();
    let crc_calc = crc16_modbus(&resp[..n - 2]);
    let crc_recv = ((resp[n - 1] as u16) << 8) | resp[n - 2] as u16;
    if crc_calc != crc_recv {
        return Err(format!("modbus_rtu CRC 校验失败（calc={crc_calc:04x} recv={crc_recv:04x}）"));
    }
    if resp[0] != want_unit {
        return Err(format!("modbus_rtu unit 不匹配（got {} want {want_unit}）", resp[0]));
    }
    let func = resp[1];
    if func & 0x7F != (want_func & 0x7F) {
        return Err(format!("modbus_rtu 功能码不匹配（got 0x{func:02x} want 0x{want_func:02x}）"));
    }
    if func & 0x80 != 0 {
        return Ok(ModbusReply::Exception(resp[2]));
    }
    let bc = resp[2] as usize;
    if bc % 2 != 0 || 3 + bc + 2 != n {
        return Err(format!("modbus_rtu 字节数与帧长不符（bc={bc} len={n}）"));
    }
    let mut regs = Vec::with_capacity(bc / 2);
    for i in 0..bc / 2 {
        regs.push(u16::from_be_bytes([resp[3 + 2 * i], resp[4 + 2 * i]]));
    }
    Ok(ModbusReply::Registers(regs))
}

/// 解析 TCP 响应（MBAP + PDU）：校 txid / protocol id / unit，再分正常/异常
pub fn parse_modbus_tcp_response(resp: &[u8], want_txid: u16, want_unit: u8) -> Result<ModbusReply, String> {
    if resp.len() < 9 {
        return Err(format!("modbus_tcp 响应过短（{} 字节）", resp.len()));
    }
    let txid = u16::from_be_bytes([resp[0], resp[1]]);
    if txid != want_txid {
        return Err(format!("modbus_tcp txid 不匹配（got {txid} want {want_txid}）"));
    }
    if resp[2] != 0 || resp[3] != 0 {
        return Err("modbus_tcp protocol id 非 0".into());
    }
    let len = u16::from_be_bytes([resp[4], resp[5]]) as usize;
    if len < 2 || resp.len() < 6 + len {
        return Err(format!("modbus_tcp MBAP 长度不符（len={len} frame={}）", resp.len()));
    }
    if resp[6] != want_unit {
        return Err(format!("modbus_tcp unit 不匹配（got {} want {want_unit}）", resp[6]));
    }
    let func = resp[7];
    if func & 0x80 != 0 {
        return Ok(ModbusReply::Exception(resp[8]));
    }
    let bc = resp[8] as usize;
    if bc % 2 != 0 || 9 + bc > 6 + len {
        return Err(format!("modbus_tcp 字节数非法（bc={bc} len={len}）"));
    }
    let mut regs = Vec::with_capacity(bc / 2);
    for i in 0..bc / 2 {
        regs.push(u16::from_be_bytes([resp[9 + 2 * i], resp[10 + 2 * i]]));
    }
    Ok(ModbusReply::Registers(regs))
}

/// 字节流抽象（串口 / 环回 TCP 都实现它，单测可注入）
pub trait ByteIo {
    fn write_bytes(&mut self, buf: &[u8]) -> Result<(), String>;
    /// 读若干字节；读超时返回 `Ok(0)`
    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, String>;
}

impl ByteIo for fs::File {
    fn write_bytes(&mut self, buf: &[u8]) -> Result<(), String> {
        self.write_all(buf).map_err(|e| e.to_string())
    }
    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        match self.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => Ok(0),
            Err(e) => Err(e.to_string()),
        }
    }
}

impl ByteIo for TcpStream {
    fn write_bytes(&mut self, buf: &[u8]) -> Result<(), String> {
        self.write_all(buf).map_err(|e| e.to_string())
    }
    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        match self.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => Ok(0),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// RTU 帧是否已收完整（用于提前结束读取）
fn rtu_frame_complete(buf: &[u8]) -> bool {
    if buf.len() < 5 {
        return false;
    }
    if buf[1] & 0x80 != 0 {
        return buf.len() >= 5;
    }
    let bc = buf[2] as usize;
    buf.len() >= 3 + bc + 2
}

/// 在给定字节流上跑一次 RTU 事务（发请求 → 收响应 → 校验）。单测用环回 TCP 当“串口”。
pub fn rtu_exchange_on<S: ByteIo + ?Sized>(io: &mut S, unit: u8, func: u8, addr: u16, qty: u16) -> Result<ModbusReply, String> {
    let req = build_modbus_rtu_request(unit, func, addr, qty);
    io.write_bytes(&req)?;
    let deadline = Instant::now() + BUS_TIMEOUT;
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    while Instant::now() < deadline {
        let mut tmp = [0u8; 128];
        match io.read_some(&mut tmp)? {
            0 => {
                if !buf.is_empty() && rtu_frame_complete(&buf) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            n => {
                buf.extend_from_slice(&tmp[..n]);
                if rtu_frame_complete(&buf) {
                    break;
                }
            }
        }
    }
    if buf.is_empty() {
        return Err("modbus_rtu 无响应（超时）".into());
    }
    parse_modbus_rtu_response(&buf, unit, func)
}

/// 打开并配置串口（POSIX：`stty` 设 raw；Windows：`mode` 设波特率）
#[cfg(unix)]
fn open_serial_port(port: &str, baud: u32) -> Result<fs::File, String> {
    // 不引 termios 依赖：用 stty 配成 raw 模式；min 0 time 10 → 读超时 ≈1 s 返回 0 字节
    let st = std::process::Command::new("stty")
        .args(["-F", port, &baud.to_string(), "raw", "-echo", "min", "0", "time", "10"])
        .status()
        .map_err(|e| format!("调用 stty 失败: {e}"))?;
    if !st.success() {
        return Err(format!("stty 配置串口 {port} 失败（exit {:?}）", st.code()));
    }
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(port)
        .map_err(|e| format!("打开串口 {port} 失败: {e}"))
}

#[cfg(windows)]
fn open_serial_port(port: &str, baud: u32) -> Result<fs::File, String> {
    let bare = port.trim_start_matches(r"\\.\");
    let _ = std::process::Command::new("cmd")
        .args(["/C", &format!("mode {bare} BAUD={baud} PARITY=N DATA=8 STOP=1")])
        .output();
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!(r"\\.\{bare}"))
        .map_err(|e| format!("打开串口 {port} 失败: {e}"))
}

/// 经串口跑一次 Modbus RTU 事务（波特率缺省 9600 8N1）
pub fn modbus_rtu_exchange(port: &str, unit: u8, func: u8, addr: u16, qty: u16) -> Result<ModbusReply, String> {
    if func != 0x03 && func != 0x04 {
        return Err(format!("modbus_rtu 仅支持 FC03/FC04（got 0x{func:02x}）"));
    }
    let mut f = open_serial_port(port, 9600)?;
    rtu_exchange_on(&mut f, unit, func, addr, qty)
}

/// 经 TCP 跑一次 Modbus TCP 事务（FC03/FC04 读保持/输入寄存器）
pub fn modbus_tcp_exchange(addr: &str, unit: u8, func: u8, reg: u16, qty: u16) -> Result<ModbusReply, String> {
    if func != 0x03 && func != 0x04 {
        return Err(format!("modbus_tcp 仅支持 FC03/FC04（got 0x{func:02x}）"));
    }
    let sa = addr
        .to_socket_addrs()
        .map_err(|e| format!("解析地址 {addr} 失败: {e}"))?
        .next()
        .ok_or_else(|| format!("地址 {addr} 无解析结果"))?;
    let mut s = TcpStream::connect_timeout(&sa, Duration::from_millis(500)).map_err(|e| format!("连接 {addr} 失败: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(800)));
    let txid: u16 = 1;
    let req = build_modbus_tcp_request(txid, unit, func, reg, qty);
    s.write_all(&req).map_err(|e| format!("写请求失败: {e}"))?;
    let mut head = [0u8; 6];
    s.read_exact(&mut head).map_err(|e| format!("读响应头失败: {e}"))?;
    let len = u16::from_be_bytes([head[4], head[5]]) as usize;
    if !(2..=260).contains(&len) {
        return Err(format!("MBAP length 非法: {len}"));
    }
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).map_err(|e| format!("读响应体失败: {e}"))?;
    let mut frame = head.to_vec();
    frame.extend_from_slice(&body);
    parse_modbus_tcp_response(&frame, txid, unit)
}

pub struct ModbusTcpDriver;
impl DeviceDriver for ModbusTcpDriver {
    fn protocol(&self) -> &'static str {
        "modbus_tcp"
    }
    fn probe(&self, dev: &DeviceEntry, _eval_ts: i64) -> DeviceStatus {
        let Some(raw) = dev.bus_addr.as_deref() else { return DeviceStatus::Suspect };
        let (addr, unit) = split_at_unit(raw, 1);
        // 正常响应或从站异常响应（说明从站在线、能应答）都算连通；超时 / 连接失败 → Suspect
        match modbus_tcp_exchange(&addr, unit, 0x03, 0, 1) {
            Ok(_) => DeviceStatus::Ok,
            Err(_) => DeviceStatus::Suspect,
        }
    }
}

pub struct ModbusRtuDriver;
impl DeviceDriver for ModbusRtuDriver {
    fn protocol(&self) -> &'static str {
        "modbus_rtu"
    }
    fn probe(&self, dev: &DeviceEntry, _eval_ts: i64) -> DeviceStatus {
        let Some(raw) = dev.bus_addr.as_deref() else { return DeviceStatus::Suspect };
        let (port, unit) = split_at_unit(raw, 1);
        match modbus_rtu_exchange(&port, unit, 0x03, 0, 1) {
            Ok(_) => DeviceStatus::Ok,
            Err(_) => DeviceStatus::Suspect,
        }
    }
}

// ============================================================================
// I2C（Linux i2c-dev）+ SHT31
// ============================================================================

/// Sensirion CRC8：多项式 0x31，初值 0xFF
pub fn crc8_sensirion(data: &[u8]) -> u8 {
    let mut crc: u8 = 0xFF;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            if crc & 0x80 != 0 {
                crc = (crc << 1) ^ 0x31;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// 解析 SHT31 6 字节读数（T_msb T_lsb T_crc RH_msb RH_lsb RH_crc）→ (温度 °C, 相对湿度 %)
pub fn parse_sht31(raw: &[u8]) -> Result<(f64, f64), String> {
    if raw.len() != 6 {
        return Err(format!("SHT31 读数应为 6 字节（got {}）", raw.len()));
    }
    if crc8_sensirion(&raw[0..2]) != raw[2] {
        return Err("SHT31 温度 CRC 校验失败".into());
    }
    if crc8_sensirion(&raw[3..5]) != raw[5] {
        return Err("SHT31 湿度 CRC 校验失败".into());
    }
    let t_raw = u16::from_be_bytes([raw[0], raw[1]]) as f64;
    let rh_raw = u16::from_be_bytes([raw[3], raw[4]]) as f64;
    let t = -45.0 + 175.0 * t_raw / 65535.0;
    let rh = 100.0 * rh_raw / 65535.0;
    Ok((t, rh))
}

/// 读 SHT31：写单次测量命令 0x2400（high repeatability，不拉伸时钟）→ 等 20 ms → 读 6 字节
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn i2c_read_sht31(path: &str, addr: u8) -> Result<Vec<u8>, String> {
    use std::os::raw::{c_int, c_ulong};
    use std::os::unix::io::AsRawFd;

    extern "C" {
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    }
    const I2C_SLAVE: c_ulong = 0x0703;

    let mut f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("打开 I2C 设备 {path} 失败: {e}"))?;
    // 绑定从地址（Linux i2c-dev 约定：后续 read/write 发往该地址）
    let rc = unsafe { ioctl(f.as_raw_fd(), I2C_SLAVE, addr as c_ulong) };
    if rc < 0 {
        return Err(format!("ioctl I2C_SLAVE(0x{addr:02x}) 失败: {}", std::io::Error::last_os_error()));
    }
    f.write_all(&[0x24, 0x00]).map_err(|e| format!("写 SHT31 命令失败: {e}"))?;
    std::thread::sleep(Duration::from_millis(20));
    let mut buf = [0u8; 6];
    f.read_exact(&mut buf).map_err(|e| format!("读 SHT31 数据失败: {e}"))?;
    Ok(buf.to_vec())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn i2c_read_sht31(_path: &str, _addr: u8) -> Result<Vec<u8>, String> {
    Err("i2c 驱动仅支持 Linux i2c-dev（/dev/i2c-N）".to_string())
}

pub struct I2cDriver;
impl DeviceDriver for I2cDriver {
    fn protocol(&self) -> &'static str {
        "i2c"
    }
    fn probe(&self, dev: &DeviceEntry, _eval_ts: i64) -> DeviceStatus {
        let Some(raw) = dev.bus_addr.as_deref() else { return DeviceStatus::Suspect };
        let (path, addr) = split_i2c_addr(raw);
        match i2c_read_sht31(&path, addr) {
            Ok(b) if parse_sht31(&b).is_ok() => DeviceStatus::Ok,
            _ => DeviceStatus::Suspect,
        }
    }
}

// ============================================================================
// 1-Wire（Linux w1-therm sysfs）+ DS18B20
// ============================================================================

/// 解析 `w1_slave` 文本：
/// ```text
/// 50 05 4b 46 7f ff 0c 10 1c : crc=1c YES
/// 50 05 4b 46 7f ff 0c 10 1c t=21500
/// ```
/// CRC 行必须以 `YES` 结尾；温度 `t=` 单位为毫摄氏度。
pub fn parse_w1_slave(text: &str) -> Result<f64, String> {
    let mut lines = text.lines();
    let l1 = lines.next().ok_or("w1_slave 为空")?;
    let l2 = lines.next().ok_or("w1_slave 缺温度行")?;
    if !l1.trim_end().ends_with("YES") {
        return Err(format!("DS18B20 CRC 校验失败（{}）", l1.trim()));
    }
    let t_pos = l2.find("t=").ok_or_else(|| format!("w1_slave 温度行无 t=：{}", l2.trim()))?;
    let num: String = l2[t_pos + 2..].chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
    let milli: i64 = num.parse().map_err(|_| format!("w1_slave 温度无法解析：{num:?}"))?;
    Ok(milli as f64 / 1000.0)
}

/// 读取 w1_slave 文件（`addr` 可以是 `w1_slave` 文件或设备目录）
pub fn read_w1_slave_file(path: &str) -> Result<String, String> {
    let p = if path.ends_with("w1_slave") {
        path.to_string()
    } else {
        format!("{}/w1_slave", path.trim_end_matches('/'))
    };
    fs::read_to_string(&p).map_err(|e| format!("读 1-Wire 文件 {p} 失败: {e}"))
}

pub struct OneWireDriver;
impl DeviceDriver for OneWireDriver {
    fn protocol(&self) -> &'static str {
        "onewire"
    }
    fn probe(&self, dev: &DeviceEntry, _eval_ts: i64) -> DeviceStatus {
        let Some(path) = dev.bus_addr.as_deref() else { return DeviceStatus::Suspect };
        match read_w1_slave_file(path).and_then(|t| parse_w1_slave(&t)) {
            Ok(_) => DeviceStatus::Ok,
            Err(_) => DeviceStatus::Suspect,
        }
    }
}

// ============================================================================
// 读数入口（device read）：协议 → 值（code / value / unit）
// ============================================================================

/// 总线读参数（`device read` 的选项）
#[derive(Debug, Clone, Default)]
pub struct BusReadOptions {
    /// Modbus 从站号（None → bus_addr 的 `@unit` → 缺省 1）
    pub unit_id: Option<u8>,
    /// Modbus 起始寄存器（FC03）
    pub register: u16,
    /// Modbus 寄存器数量（缺省 1）
    pub count: u16,
    /// `u16`（缺省）/ `i16` / `f32`（2 寄存器大端）
    pub data_type: String,
    /// 缩放：值 = 原始值 × scale（缺省 1.0）
    pub scale: f64,
    /// 输出 code 列表（缺省按协议给）
    pub codes: Vec<String>,
}

/// 一条总线读数
#[derive(Debug, Clone, PartialEq)]
pub struct BusValue {
    pub code: String,
    pub value: f64,
    pub unit: &'static str,
}

fn modbus_values(reply: ModbusReply, dev: &DeviceEntry, opts: &BusReadOptions, scale: f64) -> Result<Vec<BusValue>, String> {
    let regs = match reply {
        ModbusReply::Registers(r) => r,
        ModbusReply::Exception(c) => return Err(format!("Modbus 异常响应，异常码 {c}")),
    };
    let dtype = if opts.data_type.is_empty() { "u16" } else { opts.data_type.as_str() };
    let mut raws: Vec<f64> = Vec::new();
    match dtype {
        "u16" => raws.extend(regs.iter().map(|r| *r as f64)),
        "i16" => raws.extend(regs.iter().map(|r| (*r as i16) as f64)),
        "f32" => {
            if regs.len() < 2 || regs.len() % 2 != 0 {
                return Err("datatype=f32 需要偶数个（≥2）寄存器".into());
            }
            for pair in regs.chunks(2) {
                let b = [(pair[0] >> 8) as u8, pair[0] as u8, (pair[1] >> 8) as u8, pair[1] as u8];
                raws.push(f32::from_be_bytes(b) as f64);
            }
        }
        other => return Err(format!("未知 datatype: {other}（可用 u16 | i16 | f32）")),
    }
    let _ = dev;
    let mut out = Vec::with_capacity(raws.len());
    for (i, v) in raws.iter().enumerate() {
        let code = opts
            .codes
            .get(i)
            .cloned()
            .or_else(|| opts.codes.last().cloned())
            .unwrap_or_else(|| "QR.RD.01".to_string());
        out.push(BusValue { code, value: v * scale, unit: "" });
    }
    Ok(out)
}

/// 从真实总线/设备读取一组数值（不依赖 DB）
pub fn read_values(dev: &DeviceEntry, opts: &BusReadOptions) -> Result<Vec<BusValue>, String> {
    let addr = dev.bus_addr.as_deref().ok_or("bus_addr 为空")?;
    let scale = if opts.scale == 0.0 { 1.0 } else { opts.scale };
    match dev.protocol.as_str() {
        "modbus_tcp" => {
            let (host, unit) = split_at_unit(addr, opts.unit_id.unwrap_or(1));
            let reply = modbus_tcp_exchange(&host, unit, 0x03, opts.register, opts.count.max(1))?;
            modbus_values(reply, dev, opts, scale)
        }
        "modbus_rtu" => {
            let (port, unit) = split_at_unit(addr, opts.unit_id.unwrap_or(1));
            let reply = modbus_rtu_exchange(&port, unit, 0x03, opts.register, opts.count.max(1))?;
            modbus_values(reply, dev, opts, scale)
        }
        "i2c" => {
            let (path, i2c_addr) = split_i2c_addr(addr);
            let model = dev.model.as_deref().unwrap_or("sht31").to_lowercase();
            if model != "sht31" && model != "sht3x" {
                return Err(format!("i2c: 目前只实现 SHT31 解码（model={model}）"));
            }
            let raw = i2c_read_sht31(&path, i2c_addr)?;
            let (t, rh) = parse_sht31(&raw)?;
            let t_code = opts.codes.first().cloned().unwrap_or_else(|| "QR.RA.01".to_string());
            let rh_code = opts.codes.get(1).cloned().unwrap_or_else(|| "QR.RA.02".to_string());
            Ok(vec![BusValue { code: t_code, value: t, unit: "C" }, BusValue { code: rh_code, value: rh, unit: "%" }])
        }
        "onewire" => {
            let text = read_w1_slave_file(addr)?;
            let t = parse_w1_slave(&text)?;
            let code = opts.codes.first().cloned().unwrap_or_else(|| "QR.RA.01".to_string());
            Ok(vec![BusValue { code, value: t, unit: "C" }])
        }
        other => Err(format!("协议 {other} 不支持 device read（可用 modbus_tcp / modbus_rtu / i2c / onewire）")),
    }
}

// ============================================================================
// 注册表
// ============================================================================

/// 已注册的 driver 表（按协议名查）
pub fn registry() -> Vec<Box<dyn DeviceDriver>> {
    vec![
        Box::new(HttpProbeDriver),
        Box::new(CoapProbeDriver),
        Box::new(MqttProbeDriver),
        Box::new(ModbusTcpDriver),
        Box::new(ModbusRtuDriver),
        Box::new(I2cDriver),
        Box::new(OneWireDriver),
    ]
}

pub fn driver_for(protocol: &str) -> Option<Box<dyn DeviceDriver>> {
    registry().into_iter().find(|d| d.protocol() == protocol)
}

/// `host:port` 形式的 TCP 连通性（带超时）
pub trait TcpConnectExt {
    fn connect_timeout_host(addr: &str, timeout: Duration) -> Option<bool>;
}

impl TcpConnectExt for TcpStream {
    fn connect_timeout_host(addr: &str, timeout: Duration) -> Option<bool> {
        let sock = addr.to_socket_addrs().ok()?.next()?;
        Some(TcpStream::connect_timeout(&sock, timeout).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn dev(protocol: &str, addr: &str) -> DeviceEntry {
        DeviceEntry {
            device_id: "d1".into(),
            protocol: protocol.into(),
            bus_addr: Some(addr.into()),
            model: None,
            point_id: Some("P1".into()),
        }
    }

    /// 本地 mock Modbus TCP 从站：按请求里的 txid/unit 回 FC03 响应
    fn spawn_modbus_tcp_mock(regs: Vec<u16>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut req = [0u8; 12];
                if s.read_exact(&mut req).is_err() {
                    continue;
                }
                let qty = u16::from_be_bytes([req[10], req[11]]) as usize;
                let unit = req[6];
                let mut body = vec![unit, 0x03, (qty * 2) as u8];
                for i in 0..qty {
                    let v = regs.get(i).copied().unwrap_or(0);
                    body.extend_from_slice(&v.to_be_bytes());
                }
                let mut frame = vec![req[0], req[1], 0, 0];
                frame.extend_from_slice(&(body.len() as u16).to_be_bytes());
                frame.extend_from_slice(&body);
                let _ = s.write_all(&frame);
            }
        });
        addr
    }

    #[test]
    fn registry_covers_all_protocols_and_probe_http() {
        for p in ["http", "coap", "mqtt", "modbus_tcp", "modbus_rtu", "i2c", "onewire"] {
            assert!(driver_for(p).is_some(), "缺 {p} driver");
        }
        assert!(driver_for("unknown").is_none());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let d = HttpProbeDriver;
        assert_eq!(d.probe(&dev("http", &addr), 0), DeviceStatus::Ok, "监听中的端口应探测为 Ok");
        drop(l);
        assert_eq!(d.probe(&dev("http", &addr), 0), DeviceStatus::Suspect, "关闭后应为 Suspect");
        // 不存在的一环：modbus_tcp 连不上 → Suspect（不假报 Ok）
        assert_eq!(ModbusTcpDriver.probe(&dev("modbus_tcp", "127.0.0.1:1"), 0), DeviceStatus::Suspect);
    }

    #[test]
    fn addr_parsing_helpers() {
        assert_eq!(split_at_unit("127.0.0.1:502@3", 1), ("127.0.0.1:502".to_string(), 3));
        assert_eq!(split_at_unit("127.0.0.1:502", 1), ("127.0.0.1:502".to_string(), 1));
        assert_eq!(split_i2c_addr("/dev/i2c-1@0x44"), ("/dev/i2c-1".to_string(), 0x44));
        assert_eq!(split_i2c_addr("/dev/i2c-1"), ("/dev/i2c-1".to_string(), 0x44));
        assert_eq!(split_i2c_addr("/dev/i2c-2@0x45"), ("/dev/i2c-2".to_string(), 0x45));
    }

    #[test]
    fn modbus_rtu_and_tcp_frame_codecs() {
        // RTU 请求已知向量：unit1 fc3 addr0 qty1 → CRC=0x0a84 → 低字节先 84 0A
        assert_eq!(build_modbus_rtu_request(1, 3, 0, 1), vec![0x01, 0x03, 0x00, 0x00, 0x00, 0x01, 0x84, 0x0a]);

        // RTU 正常响应：unit1 fc3 bc4 regs 100, 200 + CRC
        let mut r = vec![1u8, 3, 4, 0, 100, 0, 200];
        let c = crc16_modbus(&r);
        r.push((c & 0xff) as u8);
        r.push((c >> 8) as u8);
        assert_eq!(parse_modbus_rtu_response(&r, 1, 3).unwrap(), ModbusReply::Registers(vec![100, 200]));

        // 改一个数据字节 → CRC 必失败
        let mut bad = r.clone();
        bad[3] = 1;
        assert!(parse_modbus_rtu_response(&bad, 1, 3).is_err(), "坏 CRC 必须被拒");

        // RTU 异常响应：unit1 fc 0x83 code 2 + CRC
        let mut e = vec![1u8, 0x83, 2];
        let c = crc16_modbus(&e);
        e.push((c & 0xff) as u8);
        e.push((c >> 8) as u8);
        assert_eq!(parse_modbus_rtu_response(&e, 1, 3).unwrap(), ModbusReply::Exception(2));

        // TCP 请求 MBAP：txid=1 unit=1 fc3 addr0 qty1 → 12 字节，length=6
        let q = build_modbus_tcp_request(1, 1, 3, 0, 1);
        assert_eq!(q, vec![0, 1, 0, 0, 0, 6, 1, 3, 0, 0, 0, 1]);

        // TCP 正常响应：txid=1 unit=1 fc3 bc2 data=100
        let f = [0u8, 1, 0, 0, 0, 5, 1, 3, 2, 0, 100];
        assert_eq!(parse_modbus_tcp_response(&f, 1, 1).unwrap(), ModbusReply::Registers(vec![100]));
        // TCP 异常响应：txid=1 unit=1 fc=0x83 code=2
        let ex = [0u8, 1, 0, 0, 0, 3, 1, 131, 2];
        assert_eq!(parse_modbus_tcp_response(&ex, 1, 1).unwrap(), ModbusReply::Exception(2));
        // txid 不匹配 → Err
        assert!(parse_modbus_tcp_response(&f, 2, 1).is_err());
    }

    #[test]
    fn modbus_tcp_probe_and_read_roundtrip() {
        let addr = spawn_modbus_tcp_mock(vec![0x0064, 0x00c8]);
        let d = dev("modbus_tcp", &addr);
        assert_eq!(ModbusTcpDriver.probe(&d, 0), DeviceStatus::Ok);

        let opts = BusReadOptions { register: 0, count: 2, scale: 1.0, codes: vec!["QR.RD.01".into(), "QR.RD.02".into()], ..Default::default() };
        let vals = read_values(&d, &opts).unwrap();
        assert_eq!(vals.len(), 2);
        assert_eq!(vals[0], BusValue { code: "QR.RD.01".into(), value: 100.0, unit: "" });
        assert_eq!(vals[1], BusValue { code: "QR.RD.02".into(), value: 200.0, unit: "" });

        // 缩放：值 × 0.1
        let opts_s = BusReadOptions { register: 0, count: 1, scale: 0.1, codes: vec![], ..Default::default() };
        let vs = read_values(&d, &opts_s).unwrap();
        assert_eq!(vs[0].value, 10.0);
        assert_eq!(vs[0].code, "QR.RD.01", "未给 code 时用缺省 QR.RD.01");

        // 单位/地址带 @unit
        let d2 = dev("modbus_tcp", &format!("{addr}@2"));
        let (host, unit) = split_at_unit(d2.bus_addr.as_deref().unwrap(), 1);
        assert_eq!(unit, 2);
        assert!(host.ends_with(&addr[addr.find(':').unwrap()..]) || host == addr);
    }

    #[test]
    fn modbus_rtu_exchange_over_mock_stream() {
        // 用环回 TCP 冒充串口：mock 从站按 RTU 帧（8 字节请求）回 7 字节响应
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut req = [0u8; 8];
                if s.read_exact(&mut req).is_err() {
                    return;
                }
                let mut resp = vec![req[0], req[1], 2, 0, 42];
                let c = crc16_modbus(&resp);
                resp.push((c & 0xff) as u8);
                resp.push((c >> 8) as u8);
                let _ = s.write_all(&resp);
            }
        });
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let reply = rtu_exchange_on(&mut s, 1, 3, 0, 1).unwrap();
        assert_eq!(reply, ModbusReply::Registers(vec![42]));
    }

    #[test]
    fn sht31_crc8_and_decode() {
        // 25.0°C → raw 0x6666；RH 50% → raw 0x8000
        let mut raw = [0u8; 6];
        raw[0..2].copy_from_slice(&0x6666u16.to_be_bytes());
        raw[2] = crc8_sensirion(&raw[0..2]);
        raw[3..5].copy_from_slice(&0x8000u16.to_be_bytes());
        raw[5] = crc8_sensirion(&raw[3..5]);
        let (t, rh) = parse_sht31(&raw).unwrap();
        assert!((t - 25.0).abs() < 0.01, "t={t}");
        assert!((rh - 50.0).abs() < 0.01, "rh={rh}");

        // 温度 CRC 坏 → Err
        let mut bad = raw;
        bad[2] ^= 0xFF;
        assert!(parse_sht31(&bad).is_err(), "坏 CRC 必须被拒");
        // 湿度 CRC 坏 → Err
        let mut bad2 = raw;
        bad2[5] ^= 0x01;
        assert!(parse_sht31(&bad2).is_err());
        // 长度不对 → Err
        assert!(parse_sht31(&raw[..5]).is_err());
    }

    #[test]
    fn onewire_parse_probe_and_read_from_sysfs_text() {
        let p = std::env::temp_dir().join(format!("auto_env_w1_{}", std::process::id()));
        let _ = fs::create_dir_all(&p);
        let f = p.join("w1_slave");
        fs::write(&f, "50 05 4b 46 7f ff 0c 10 1c : crc=1c YES\n50 05 4b 46 7f ff 0c 10 1c t=21500\n").unwrap();
        let d = DeviceEntry {
            device_id: "t1".into(),
            protocol: "onewire".into(),
            bus_addr: Some(p.to_string_lossy().to_string()),
            model: Some("ds18b20".into()),
            point_id: Some("P1".into()),
        };
        assert_eq!(OneWireDriver.probe(&d, 0), DeviceStatus::Ok);
        let vals = read_values(&d, &BusReadOptions::default()).unwrap();
        assert_eq!(vals.len(), 1);
        assert!((vals[0].value - 21.5).abs() < 1e-9);
        assert_eq!(vals[0].code, "QR.RA.01");
        assert_eq!(vals[0].unit, "C");

        // 直接给 w1_slave 文件路径也接受
        let d_file = DeviceEntry { bus_addr: Some(f.to_string_lossy().to_string()), ..d.clone() };
        assert_eq!(OneWireDriver.probe(&d_file, 0), DeviceStatus::Ok);

        // CRC 行非 YES → 解析失败 + 探测 Suspect
        fs::write(&f, "50 05 4b 46 7f ff 0c 10 1c : crc=1c NO\n50 05 4b 46 7f ff 0c 10 1c t=21500\n").unwrap();
        assert!(parse_w1_slave(&fs::read_to_string(&f).unwrap()).is_err());
        assert_eq!(OneWireDriver.probe(&d, 0), DeviceStatus::Suspect);

        // 文件不存在 → Suspect
        let d_missing = DeviceEntry { bus_addr: Some(p.join("nope").to_string_lossy().to_string()), ..d.clone() };
        assert_eq!(OneWireDriver.probe(&d_missing, 0), DeviceStatus::Suspect);
        let _ = fs::remove_dir_all(&p);
    }
}
