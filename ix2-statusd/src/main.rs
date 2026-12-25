use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fmt::Write as FmtWrite;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::path::Path;
use std::process;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct FsStat {
    mountpoint: String,
    device: String,
    fstype: String,
    size: u64,
    free: u64,
    avail: u64,
}

struct NetDev {
    name: String,
    rx_bytes: u64,
    rx_errs: u64,
    tx_bytes: u64,
    tx_errs: u64,
    carrier: Option<u8>,
    speed: Option<i64>,
    ipv4: Vec<String>,
    ipv6: Vec<String>,
}

struct HwmonData {
    temp1_c: Option<f64>,
    temp2_c: Option<f64>,
    pwm1: Option<u64>,
    pwm1_enable: Option<u64>,
    temp2_crit_alarm: Option<u64>,
}

struct SmartCache {
    raw_prom: String,
    standby: Option<u64>,
    passed: Option<u64>,
    temp_c: Option<f64>,
}

struct Snapshot {
    hostname: String,
    ix2_version: String,
    boot_slot: String,
    now_secs: f64,
    uptime_secs: f64,
    boot_time_secs: f64,
    load: (f64, f64, f64),
    cpu: [f64; 8], // user, nice, system, idle, iowait, irq, softirq, steal
    mem: BTreeMap<String, u64>,
    filesystems: Vec<FsStat>,
    backup_mounted: bool,
    netdevs: Vec<NetDev>,
    hwmon: HwmonData,
    wg_handshake_age: Option<f64>,
    wg_up: bool,
    restic_up: bool,
    dropbear_up: bool,
    smart: SmartCache,
    extra_prom: String,
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn get_now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn read_uptime() -> f64 {
    read_trimmed("/proc/uptime")
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn read_loadavg() -> (f64, f64, f64) {
    if let Some(s) = read_trimmed("/proc/loadavg") {
        let mut it = s.split_whitespace();
        let l1 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let l5 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let l15 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        return (l1, l5, l15);
    }
    (0.0, 0.0, 0.0)
}

fn read_cpu_stat() -> ([f64; 8], f64) {
    let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = if clk_tck > 0 { clk_tck as f64 } else { 100.0 };
    let mut cpu = [0.0f64; 8];
    let mut btime = 0.0f64;
    if let Ok(content) = fs::read_to_string("/proc/stat") {
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("cpu0 ") {
                for (i, tok) in rest.split_whitespace().take(8).enumerate() {
                    if let Ok(v) = tok.parse::<u64>() {
                        cpu[i] = v as f64 / hz;
                    }
                }
            } else if let Some(rest) = line.strip_prefix("btime ") {
                if let Ok(v) = rest.trim().parse::<f64>() {
                    btime = v;
                }
            }
        }
    }
    (cpu, btime)
}

fn read_meminfo() -> BTreeMap<String, u64> {
    let mut map = BTreeMap::new();
    if let Ok(content) = fs::read_to_string("/proc/meminfo") {
        for line in content.lines() {
            if let Some((k, rest)) = line.split_once(':') {
                if let Some(val_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = val_str.parse::<u64>() {
                        map.insert(k.trim().to_string(), kb * 1024);
                    }
                }
            }
        }
    }
    map
}

fn read_boot_slot() -> String {
    if let Some(cmdline) = read_trimmed("/proc/cmdline") {
        for tok in cmdline.split_whitespace() {
            if let Some(slot) = tok.strip_prefix("ix2.slot=") {
                return slot.to_string();
            }
        }
    }
    "none".to_string()
}

fn statvfs_path(path: &str) -> Option<(u64, u64, u64)> {
    let cpath = CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    let frsize = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
    let size = (st.f_blocks as u64).saturating_mul(frsize);
    let free = (st.f_bfree as u64).saturating_mul(frsize);
    let avail = (st.f_bavail as u64).saturating_mul(frsize);
    Some((size, free, avail))
}

fn read_filesystems() -> (Vec<FsStat>, bool) {
    let mut out = Vec::new();
    let mut backup_mounted = false;
    let wanted = ["/mnt/backup", "/data"];
    if let Ok(content) = fs::read_to_string("/proc/mounts") {
        for line in content.lines() {
            let mut it = line.split_whitespace();
            let dev = match it.next() { Some(s) => s, None => continue };
            let mnt = match it.next() { Some(s) => s, None => continue };
            let fstype = match it.next() { Some(s) => s, None => continue };
            if wanted.contains(&mnt) {
                if mnt == "/mnt/backup" {
                    backup_mounted = true;
                }
                if let Some((size, free, avail)) = statvfs_path(mnt) {
                    out.push(FsStat {
                        mountpoint: mnt.to_string(),
                        device: dev.to_string(),
                        fstype: fstype.to_string(),
                        size,
                        free,
                        avail,
                    });
                }
            }
        }
    }
    (out, backup_mounted)
}

fn read_ifaddrs() -> BTreeMap<String, (Vec<String>, Vec<String>)> {
    let mut map: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    unsafe {
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return map;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
                let family = (*ifa.ifa_addr).sa_family as i32;
                let entry = map.entry(name).or_insert_with(|| (Vec::new(), Vec::new()));
                if family == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    entry.0.push(ip.to_string());
                } else if family == libc::AF_INET6 {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                    // Skip link-local fe80:: unless it's the only one
                    if !ip.to_string().starts_with("fe80:") {
                        entry.1.push(ip.to_string());
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifap);
    }
    map
}

fn read_netdevs() -> Vec<NetDev> {
    let addrs = read_ifaddrs();
    let mut out = Vec::new();
    if let Ok(content) = fs::read_to_string("/proc/net/dev") {
        for line in content.lines().skip(2) {
            let (name_raw, rest) = match line.split_once(':') {
                Some(v) => v,
                None => continue,
            };
            let name = name_raw.trim().to_string();
            if name == "lo" {
                continue;
            }
            let cols: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|s| s.parse::<u64>().ok())
                .collect();
            if cols.len() < 11 {
                continue;
            }
            let carrier = read_trimmed(&format!("/sys/class/net/{}/carrier", name))
                .and_then(|s| s.parse::<u8>().ok());
            let speed = read_trimmed(&format!("/sys/class/net/{}/speed", name))
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|&v| v > 0);
            let (ipv4, ipv6) = addrs.get(&name).cloned().unwrap_or_default();
            out.push(NetDev {
                name,
                rx_bytes: cols[0],
                rx_errs: cols[2],
                tx_bytes: cols[8],
                tx_errs: cols[10],
                carrier,
                speed,
                ipv4,
                ipv6,
            });
        }
    }
    out
}

fn read_hwmon() -> HwmonData {
    let mut data = HwmonData {
        temp1_c: None,
        temp2_c: None,
        pwm1: None,
        pwm1_enable: None,
        temp2_crit_alarm: None,
    };
    if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
        for entry in entries.flatten() {
            let base = entry.path();
            let name = fs::read_to_string(base.join("name"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if name == "lm63" {
                data.temp1_c = fs::read_to_string(base.join("temp1_input"))
                    .ok()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .map(|v| v / 1000.0);
                data.temp2_c = fs::read_to_string(base.join("temp2_input"))
                    .ok()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .map(|v| v / 1000.0);
                data.pwm1 = fs::read_to_string(base.join("pwm1"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok());
                data.pwm1_enable = fs::read_to_string(base.join("pwm1_enable"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok());
                data.temp2_crit_alarm = fs::read_to_string(base.join("temp2_crit_alarm"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok());
                break;
            }
        }
    }
    data
}

fn process_running(comm: &str) -> bool {
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if let Ok(c) = fs::read_to_string(entry.path().join("comm")) {
                if c.trim() == comm {
                    return true;
                }
            }
        }
    }
    false
}

fn read_wg_handshake_age(now_secs: f64) -> Option<f64> {
    // Written by ix2-net-watchdog or read directly via /run/metrics/wg.prom
    // Format: ix2_wg_latest_handshake_timestamp <epoch>
    if let Ok(content) = fs::read_to_string("/run/metrics/wg.prom") {
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("ix2_wg_latest_handshake_timestamp ") {
                if let Ok(ts) = rest.trim().parse::<f64>() {
                    if ts > 0.0 {
                        return Some((now_secs - ts).max(0.0));
                    }
                    return Some(999999.0);
                }
            }
        }
    }
    None
}

fn read_smart_and_extra_prom() -> (SmartCache, String) {
    let mut smart = SmartCache {
        raw_prom: String::new(),
        standby: None,
        passed: None,
        temp_c: None,
    };
    let mut extra = String::new();
    let dir = Path::new("/run/metrics");
    if let Ok(entries) = fs::read_dir(dir) {
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.extension().and_then(|e| e.to_str()) != Some("prom") {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&p) {
                if p.file_name().and_then(|n| n.to_str()) == Some("smart.prom") {
                    for line in content.lines() {
                        if let Some(v) = line.strip_prefix("ix2_hdd_standby ") {
                            smart.standby = v.trim().parse().ok();
                        } else if let Some(v) = line.strip_prefix("ix2_hdd_smart_passed ") {
                            smart.passed = v.trim().parse().ok();
                        } else if let Some(v) = line.strip_prefix("ix2_hdd_temp_celsius ") {
                            smart.temp_c = v.trim().parse().ok();
                        }
                    }
                    smart.raw_prom = content;
                } else {
                    extra.push_str(&content);
                    if !extra.ends_with('\n') {
                        extra.push('\n');
                    }
                }
            }
        }
    }
    (smart, extra)
}

fn collect() -> Snapshot {
    let now_secs = get_now_secs();
    let uptime_secs = read_uptime();
    let (cpu, btime) = read_cpu_stat();
    let boot_time_secs = if btime > 0.0 { btime } else { (now_secs - uptime_secs).max(0.0) };
    let (filesystems, backup_mounted) = read_filesystems();
    let wg_handshake_age = read_wg_handshake_age(now_secs);
    let wg_up = wg_handshake_age.map(|a| a < 300.0).unwrap_or(false);
    let (smart, extra_prom) = read_smart_and_extra_prom();

    Snapshot {
        hostname: read_trimmed("/proc/sys/kernel/hostname").unwrap_or_else(|| "ix2-200".into()),
        ix2_version: read_trimmed("/etc/ix2-version").unwrap_or_else(|| "dev".into()),
        boot_slot: read_boot_slot(),
        now_secs,
        uptime_secs,
        boot_time_secs,
        load: read_loadavg(),
        cpu,
        mem: read_meminfo(),
        filesystems,
        backup_mounted,
        netdevs: read_netdevs(),
        hwmon: read_hwmon(),
        wg_handshake_age,
        wg_up,
        restic_up: process_running("rust-restic-res"), // /proc/pid/comm truncates at 15 chars
        dropbear_up: process_running("dropbear"),
        smart,
        extra_prom,
    }
}

fn render_metrics(s: &Snapshot) -> String {
    let mut out = String::with_capacity(4096);
    let _ = writeln!(out, "# HELP node_time_seconds System time in seconds since epoch (1970).");
    let _ = writeln!(out, "# TYPE node_time_seconds gauge");
    let _ = writeln!(out, "node_time_seconds {:.3}", s.now_secs);

    let _ = writeln!(out, "# HELP node_boot_time_seconds Node boot time, in unixtime.");
    let _ = writeln!(out, "# TYPE node_boot_time_seconds gauge");
    let _ = writeln!(out, "node_boot_time_seconds {:.0}", s.boot_time_secs);

    let _ = writeln!(out, "# TYPE node_load1 gauge");
    let _ = writeln!(out, "node_load1 {:.2}", s.load.0);
    let _ = writeln!(out, "# TYPE node_load5 gauge");
    let _ = writeln!(out, "node_load5 {:.2}", s.load.1);
    let _ = writeln!(out, "# TYPE node_load15 gauge");
    let _ = writeln!(out, "node_load15 {:.2}", s.load.2);

    let modes = ["user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal"];
    let _ = writeln!(out, "# TYPE node_cpu_seconds_total counter");
    for (i, m) in modes.iter().enumerate() {
        let _ = writeln!(out, "node_cpu_seconds_total{{cpu=\"0\",mode=\"{}\"}} {:.2}", m, s.cpu[i]);
    }

    for key in ["MemTotal", "MemFree", "MemAvailable", "Buffers", "Cached"] {
        if let Some(&v) = s.mem.get(key) {
            let _ = writeln!(out, "# TYPE node_memory_{}_bytes gauge", key);
            let _ = writeln!(out, "node_memory_{}_bytes {}", key, v);
        }
    }

    if !s.filesystems.is_empty() {
        let _ = writeln!(out, "# TYPE node_filesystem_size_bytes gauge");
        let _ = writeln!(out, "# TYPE node_filesystem_free_bytes gauge");
        let _ = writeln!(out, "# TYPE node_filesystem_avail_bytes gauge");
        for fs in &s.filesystems {
            let lbl = format!("device=\"{}\",fstype=\"{}\",mountpoint=\"{}\"", fs.device, fs.fstype, fs.mountpoint);
            let _ = writeln!(out, "node_filesystem_size_bytes{{{}}} {}", lbl, fs.size);
            let _ = writeln!(out, "node_filesystem_free_bytes{{{}}} {}", lbl, fs.free);
            let _ = writeln!(out, "node_filesystem_avail_bytes{{{}}} {}", lbl, fs.avail);
        }
    }

    let _ = writeln!(out, "# TYPE node_network_receive_bytes_total counter");
    let _ = writeln!(out, "# TYPE node_network_transmit_bytes_total counter");
    let _ = writeln!(out, "# TYPE node_network_receive_errs_total counter");
    let _ = writeln!(out, "# TYPE node_network_transmit_errs_total counter");
    let _ = writeln!(out, "# TYPE node_network_carrier gauge");
    for n in &s.netdevs {
        let _ = writeln!(out, "node_network_receive_bytes_total{{device=\"{}\"}} {}", n.name, n.rx_bytes);
        let _ = writeln!(out, "node_network_transmit_bytes_total{{device=\"{}\"}} {}", n.name, n.tx_bytes);
        let _ = writeln!(out, "node_network_receive_errs_total{{device=\"{}\"}} {}", n.name, n.rx_errs);
        let _ = writeln!(out, "node_network_transmit_errs_total{{device=\"{}\"}} {}", n.name, n.tx_errs);
        if let Some(c) = n.carrier {
            let _ = writeln!(out, "node_network_carrier{{device=\"{}\"}} {}", n.name, c);
        }
    }

    let _ = writeln!(out, "# TYPE node_hwmon_temp_celsius gauge");
    if let Some(t1) = s.hwmon.temp1_c {
        let _ = writeln!(out, "node_hwmon_temp_celsius{{chip=\"lm63\",sensor=\"temp1\"}} {:.2}", t1);
    }
    if let Some(t2) = s.hwmon.temp2_c {
        let _ = writeln!(out, "node_hwmon_temp_celsius{{chip=\"lm63\",sensor=\"temp2\"}} {:.2}", t2);
    }
    if let Some(p) = s.hwmon.pwm1 {
        let _ = writeln!(out, "# TYPE node_hwmon_pwm gauge");
        let _ = writeln!(out, "node_hwmon_pwm{{chip=\"lm63\",sensor=\"pwm1\"}} {}", p);
    }
    if let Some(a) = s.hwmon.temp2_crit_alarm {
        let _ = writeln!(out, "# TYPE ix2_hwmon_crit_alarm gauge");
        let _ = writeln!(out, "ix2_hwmon_crit_alarm {}", a);
    }

    let _ = writeln!(out, "# TYPE ix2_boot_slot gauge");
    let _ = writeln!(out, "ix2_boot_slot{{slot=\"{}\",version=\"{}\"}} 1", s.boot_slot, s.ix2_version);
    let _ = writeln!(out, "# TYPE ix2_storage_mounted gauge");
    let _ = writeln!(out, "ix2_storage_mounted {}", if s.backup_mounted { 1 } else { 0 });
    let _ = writeln!(out, "# TYPE ix2_restic_rest_up gauge");
    let _ = writeln!(out, "ix2_restic_rest_up {}", if s.restic_up { 1 } else { 0 });
    let _ = writeln!(out, "# TYPE ix2_wg_up gauge");
    let _ = writeln!(out, "ix2_wg_up {}", if s.wg_up { 1 } else { 0 });
    if let Some(age) = s.wg_handshake_age {
        let _ = writeln!(out, "# TYPE ix2_wg_handshake_age_seconds gauge");
        let _ = writeln!(out, "ix2_wg_handshake_age_seconds {:.0}", age);
    }
    if !s.smart.raw_prom.is_empty() {
        out.push_str(&s.smart.raw_prom);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    if !s.extra_prom.is_empty() {
        out.push_str(&s.extra_prom);
    }
    out
}

fn fmt_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut idx = 0;
    while v >= 1024.0 && idx < UNITS.len() - 1 {
        v /= 1024.0;
        idx += 1;
    }
    format!("{:.1} {}", v, UNITS[idx])
}

fn fmt_duration(secs: f64) -> String {
    let s = secs as u64;
    let d = s / 86400;
    let h = (s % 86400) / 3600;
    let m = (s % 3600) / 60;
    if d > 0 {
        format!("{}d {}h {}m", d, h, m)
    } else if h > 0 {
        format!("{}h {}m", h, m)
    } else {
        format!("{}m {}s", m, s % 60)
    }
}

fn badge(ok: bool, yes: &str, no: &str) -> String {
    if ok {
        format!("<span class=\"ok\">{}</span>", yes)
    } else {
        format!("<span class=\"bad\">{}</span>", no)
    }
}

fn render_html(s: &Snapshot) -> String {
    let overall_ok = s.wg_up
        && s.backup_mounted
        && s.restic_up
        && s.hwmon.temp2_crit_alarm.unwrap_or(0) == 0
        && s.smart.passed.unwrap_or(1) == 1;

    let mut out = String::with_capacity(4096);
    let _ = write!(
        out,
        "<!doctype html><html><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta http-equiv=\"refresh\" content=\"30\">\
<title>{} — ix2-200 Status</title>\
<style>\
body{{font-family:system-ui,-apple-system,sans-serif;background:#111;color:#eee;max-width:720px;margin:24px auto;padding:0 16px;line-height:1.45}}\
h1{{font-size:1.3rem;margin:0 0 12px;display:flex;justify-content:space-between;align-items:center}}\
.card{{background:#1c1c1c;border:1px solid #2e2e2e;border-radius:8px;padding:12px 16px;margin-bottom:14px}}\
h2{{font-size:0.95rem;color:#9ab;margin:0 0 8px;text-transform:uppercase;letter-spacing:.04em}}\
table{{width:100%;border-collapse:collapse;font-size:0.92rem}}\
td{{padding:4px 0;border-bottom:1px solid #262626}}td:first-child{{color:#aaa;width:42%}}tr:last-child td{{border-bottom:none}}\
.ok{{color:#4ade80;font-weight:600}}.bad{{color:#f87171;font-weight:600}}.warn{{color:#fbbf24;font-weight:600}}\
code{{font-family:ui-monospace,monospace;font-size:0.88rem;color:#cbd5e1}}\
</style></head><body>\
<h1><span>{} (ix2-200)</span>{}</h1>",
        s.hostname,
        s.hostname,
        badge(overall_ok, "ALL OK", "ATTENTION")
    );

    // System card
    let mem_total = *s.mem.get("MemTotal").unwrap_or(&0);
    let mem_avail = *s.mem.get("MemAvailable").unwrap_or(&0);
    let _ = write!(
        out,
        "<div class=\"card\"><h2>System</h2><table>\
<tr><td>Uptime</td><td>{}</td></tr>\
<tr><td>Firmware / Slot</td><td><code>{}</code> (slot {})</td></tr>\
<tr><td>Load Avg</td><td>{:.2} / {:.2} / {:.2}</td></tr>\
<tr><td>Memory</td><td>{} free / {} total</td></tr>\
</table></div>",
        fmt_duration(s.uptime_secs),
        s.ix2_version,
        s.boot_slot,
        s.load.0,
        s.load.1,
        s.load.2,
        fmt_bytes(mem_avail),
        fmt_bytes(mem_total)
    );

    // Network card
    let _ = write!(out, "<div class=\"card\"><h2>Network &amp; Tunnel</h2><table>");
    let wg_text = match s.wg_handshake_age {
        Some(a) if a < 300.0 => format!("{} (handshake {} ago)", badge(true, "CONNECTED", ""), fmt_duration(a)),
        Some(a) if a < 900000.0 => format!("{} (stale {} ago)", badge(false, "", "STALE"), fmt_duration(a)),
        _ => badge(false, "", "DISCONNECTED"),
    };
    let _ = write!(out, "<tr><td>WireGuard Hub</td><td>{}</td></tr>", wg_text);
    for n in &s.netdevs {
        let v4 = if n.ipv4.is_empty() { "-".to_string() } else { n.ipv4.join(", ") };
        let v6 = if n.ipv6.is_empty() { "-".to_string() } else { n.ipv6.join(", ") };
        let link = match (n.carrier, n.speed) {
            (Some(1), Some(spd)) => format!("up ({} Mbps)", spd),
            (Some(1), None) => "up".to_string(),
            (Some(0), _) => "down".to_string(),
            _ => "-".to_string(),
        };
        let _ = write!(
            out,
            "<tr><td><code>{}</code> ({})</td><td>IPv4: <code>{}</code><br>IPv6: <code>{}</code><br>RX {} / TX {}</td></tr>",
            n.name,
            link,
            v4,
            v6,
            fmt_bytes(n.rx_bytes),
            fmt_bytes(n.tx_bytes)
        );
    }
    let _ = write!(out, "</table></div>");

    // Thermal card
    let t1 = s.hwmon.temp1_c.map(|v| format!("{:.1} &deg;C", v)).unwrap_or_else(|| "-".into());
    let t2 = s.hwmon.temp2_c.map(|v| format!("{:.1} &deg;C", v)).unwrap_or_else(|| "-".into());
    let pwm = s.hwmon.pwm1.map(|v| format!("{}% ({}/255)", (v * 100) / 255, v)).unwrap_or_else(|| "-".into());
    let hdd_temp = match (s.smart.standby, s.smart.temp_c) {
        (Some(1), _) => "<span class=\"ok\">Standby (spun down)</span>".to_string(),
        (_, Some(t)) => format!("{:.0} &deg;C", t),
        _ => "-".to_string(),
    };
    let _ = write!(
        out,
        "<div class=\"card\"><h2>Thermal &amp; Fan</h2><table>\
<tr><td>Board Temp (LM63)</td><td>{}</td></tr>\
<tr><td>SoC Diode Temp</td><td>{}</td></tr>\
<tr><td>Fan PWM</td><td>{}</td></tr>\
<tr><td>HDD Temp / State</td><td>{}</td></tr>\
</table></div>",
        t1, t2, pwm, hdd_temp
    );

    // Storage & Services card
    let _ = write!(out, "<div class=\"card\"><h2>Storage &amp; Services</h2><table>");
    let _ = write!(
        out,
        "<tr><td>Backup Mount</td><td>{}</td></tr>",
        badge(s.backup_mounted, "MOUNTED (/mnt/backup)", "UNMOUNTED")
    );
    for fs in &s.filesystems {
        let used = fs.size.saturating_sub(fs.free);
        let pct = if fs.size > 0 { (used as f64 * 100.0) / fs.size as f64 } else { 0.0 };
        let _ = write!(
            out,
            "<tr><td><code>{}</code> ({})</td><td>{} / {} ({:.1}% used, {} avail)</td></tr>",
            fs.mountpoint,
            fs.fstype,
            fmt_bytes(used),
            fmt_bytes(fs.size),
            pct,
            fmt_bytes(fs.avail)
        );
    }
    let smart_html = match s.smart.passed {
        Some(1) => badge(true, "PASSED", ""),
        Some(0) => badge(false, "", "FAILED"),
        _ => "<span class=\"warn\">PENDING</span>".to_string(),
    };
    let _ = write!(out, "<tr><td>HDD SMART Health</td><td>{}</td></tr>", smart_html);
    let _ = write!(out, "<tr><td>Restic Server</td><td>{}</td></tr>", badge(s.restic_up, "RUNNING", "STOPPED"));
    let _ = write!(out, "<tr><td>SSH (Dropbear)</td><td>{}</td></tr>", badge(s.dropbear_up, "RUNNING", "STOPPED"));
    let _ = write!(out, "</table></div></body></html>");
    out
}

fn handle_client(mut stream: TcpStream, is_metrics_port: bool) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buf = [0u8; 2048];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let first = req.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    if method != "GET" && method != "HEAD" {
        let _ = stream.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        return;
    }

    let snap = collect();
    let (status, ctype, body) = if is_metrics_port {
        if path == "/metrics" {
            ("200 OK", "text/plain; version=0.0.4; charset=utf-8", render_metrics(&snap))
        } else {
            ("404 Not Found", "text/plain", "Not Found\n".to_string())
        }
    } else if path == "/" || path == "/status" {
        ("200 OK", "text/html; charset=utf-8", render_html(&snap))
    } else if path == "/healthz" {
        let ok = snap.wg_up && snap.backup_mounted && snap.restic_up;
        if ok {
            ("200 OK", "text/plain", "ok\n".to_string())
        } else {
            ("503 Service Unavailable", "text/plain", "degraded\n".to_string())
        }
    } else {
        ("404 Not Found", "text/plain", "Not Found\n".to_string())
    };

    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        ctype,
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    if method == "GET" {
        let _ = stream.write_all(body.as_bytes());
    }
}

fn serve_loop(addr: String, is_metrics: bool) {
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ix2-statusd: bind {} failed: {}", addr, e);
            process::exit(1);
        }
    };
    eprintln!("ix2-statusd {} listening on {} (metrics={})", VERSION, addr, is_metrics);
    for stream in listener.incoming().flatten() {
        let _ = thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || handle_client(stream, is_metrics));
    }
}

fn button_listener() {
    use std::fs::File;
    use std::process::Command;

    // Linux input_event on 32-bit ARM with 64-bit time_t or 32-bit time_t:
    // Kernel evdev ABI uses `__kernel_ulong_t` (u32 on 32-bit ARM) -> 16 bytes:
    //   tv_sec: u32, tv_usec: u32, ev_type: u16, code: u16, value: i32
    const EV_KEY: u16 = 1;
    const KEY_POWER: u16 = 116;
    const KEY_COPY: u16 = 133;

    let mut file = match File::open("/dev/input/event0") {
        Ok(f) => f,
        Err(_) => return,
    };
    let mut buf = [0u8; 16];
    while file.read_exact(&mut buf).is_ok() {
        let ev_type = u16::from_ne_bytes([buf[8], buf[9]]);
        let code = u16::from_ne_bytes([buf[10], buf[11]]);
        let value = i32::from_ne_bytes([buf[12], buf[13], buf[14], buf[15]]);
        if ev_type != EV_KEY || value != 1 {
            continue;
        }
        if code == KEY_POWER {
            eprintln!("ix2-statusd: Power button pressed — initiating clean poweroff");
            let _ = Command::new("/bin/sh")
                .args(["-c", "/etc/init.d/S70restic-rest stop; sync; umount /mnt/backup 2>/dev/null; poweroff"])
                .status();
        } else if code == KEY_COPY {
            eprintln!("ix2-statusd: OTB button pressed — forcing WireGuard reconnect");
            let _ = Command::new("/usr/sbin/ix2-net-watchdog")
                .arg("--force")
                .status();
        }
    }
}

fn main() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let mut status_listen = "[::]:80".to_string();
    let mut metrics_listen = "[::]:9100".to_string();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--status-listen" => {
                i += 1;
                if i < args.len() {
                    status_listen = args[i].clone();
                }
            }
            "--metrics-listen" => {
                i += 1;
                if i < args.len() {
                    metrics_listen = args[i].clone();
                }
            }
            "-V" | "--version" => {
                println!("ix2-statusd {}", VERSION);
                return;
            }
            _ => {}
        }
        i += 1;
    }

    let _ = thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(button_listener);
    let m_addr = metrics_listen.clone();
    let _ = thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || serve_loop(m_addr, true));
    serve_loop(status_listen, false);
}
