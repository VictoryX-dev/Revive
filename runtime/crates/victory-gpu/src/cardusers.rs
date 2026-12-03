//! Who uses the card's memory: the whole card as the system counts it, for
//! every process, against this process's part, with whether the foreground
//! window is ours (`VICTORY_CARD_USERS`, on unless `0`; a measurement only).
//!
//! Why: in every run of 2026-11-27 and 2026-11-28 the system's budget of
//! the card's memory for this process (`QueryVideoMemoryInfo`, the local
//! group) fell from 15,419 MB to 11.0 to 13.1 GB while the world first
//! loaded, when our own use had grown to 8.2 to 9.8 GB, and never came
//! back. It fell with windows of title memory kept off the card
//! (`VICTORY_WINDOWS_BAR_MB=0`, the run of 18:39: to 12,336 MB), without
//! frame generation (18:31: 11,908 MB; 15:14, no upscaling: 11,899 MB) and
//! at a 1440p output (11,058 to 12,595 MB), so neither of those is it. The
//! new budget was our use at that moment plus 2.8 to 3.4 GB every time,
//! and in some runs it went back and forth between the two values within
//! a second. DXGI says only this process's budget and use; what the other
//! processes hold of the card, and whether the system had taken the
//! foreground from us, it does not say.
//!
//! This says both, from the system's GPU memory counters (PDH: `GPU
//! Adapter Memory` and `GPU Process Memory`, the numbers Task Manager
//! shows), on a thread of its own: once when the device is made, at every
//! line `video memory as the system counts it` (before and after the swap
//! chain is made, when its buffers are made again, when the budget
//! changes), and every 30 s. One line `who uses the card` each time: the
//! card's memory in use by all processes, ours and the others' (the
//! largest by name), the same of the PC's memory shared with the card,
//! this process's use of other adapters (an integrated GPU), and the
//! foreground window's process.
//!
//! The others' part is the adapter's count less ours: a process's own
//! counter can say more than it holds on the card (on the owner's PC, with
//! the game not running, one process said 13.4 GB while the whole card had
//! 3.4 GB in use), so the largest are named with their own counters only as
//! a hint of who it is. Read so with the game not running, the other
//! processes held 3,316 MB of the card's 16,191 MB: 12,875 MB left, where
//! the budget settled in the run of 00:46.

/// Parsed name of a `GPU Process Memory` or `GPU Adapter Memory` instance:
/// the process (none for an adapter's) and the adapter's LUID (high part,
/// low part), as in `pid_1234_luid_0x00000000_0x0000C2B5_phys_0`.
pub(crate) fn parse_instance(name: &str) -> Option<(Option<u32>, (u32, u32))> {
    let pid = match name.find("pid_") {
        Some(at) => {
            let digits: String = name[at + 4..].chars().take_while(char::is_ascii_digit).collect();
            Some(digits.parse().ok()?)
        }
        None => None,
    };
    let at = name.find("luid_0x")? + 7;
    let high = u32::from_str_radix(name.get(at..at + 8)?, 16).ok()?;
    let rest = name.get(at + 8..)?.strip_prefix("_0x")?;
    let low = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
    Some((pid, (high, low)))
}

/// Whether the line is made (`VICTORY_CARD_USERS`, on unless `0`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_USERS").is_none_or(|v| v != "0"))
}

#[cfg(windows)]
pub(crate) use live::{ask, start};

#[cfg(windows)]
mod live {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Condvar, Mutex, OnceLock};
    use windows_sys::Win32::System::Performance::*;

    /// The adapter in use (high part, low part of its LUID).
    static LUID: OnceLock<(u32, u32)> = OnceLock::new();
    /// Why lines were asked for and not said yet.
    static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static WAKE: Condvar = Condvar::new();
    /// A line at least this often without being asked.
    const EVERY: std::time::Duration = std::time::Duration::from_secs(30);

    /// Starts the thread for the adapter of LUID `high`, `low` (once).
    pub(crate) fn start(high: u32, low: u32) {
        if !on() || LUID.set((high, low)).is_err() {
            return;
        }
        let _ = std::thread::Builder::new().name("victory-card-users".into()).spawn(run);
        ask("when the device was made");
    }

    /// A line as soon as the thread can say it, `why` in it.
    pub(crate) fn ask(why: &str) {
        if !on() || LUID.get().is_none() {
            return;
        }
        ASKED.lock().unwrap_or_else(|e| e.into_inner()).push(why.to_owned());
        WAKE.notify_one();
    }

    /// A PDH query of the four counters, used by the thread alone.
    struct Query {
        query: PDH_HQUERY,
        /// Process dedicated, process shared, adapter dedicated, adapter
        /// shared.
        counters: [PDH_HCOUNTER; 4],
    }

    impl Query {
        fn open() -> Result<Query, u32> {
            let mut query: PDH_HQUERY = std::ptr::null_mut();
            // SAFETY: an out pointer to a live handle.
            let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
            if status != 0 {
                return Err(status);
            }
            let paths = [
                r"\GPU Process Memory(*)\Dedicated Usage",
                r"\GPU Process Memory(*)\Shared Usage",
                r"\GPU Adapter Memory(*)\Dedicated Usage",
                r"\GPU Adapter Memory(*)\Shared Usage",
            ];
            let mut counters = [std::ptr::null_mut(); 4];
            for (path, counter) in paths.iter().zip(&mut counters) {
                let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
                // SAFETY: a terminated string and an out pointer, both live.
                let status = unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, counter) };
                if status != 0 {
                    // SAFETY: the query opened above.
                    unsafe { PdhCloseQuery(query) };
                    return Err(status);
                }
            }
            Ok(Query { query, counters })
        }

        /// Every instance of each counter now, by name.
        fn sample(&self) -> Option<[Vec<(String, u64)>; 4]> {
            // SAFETY: the query is open.
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return None;
            }
            let mut out: [Vec<(String, u64)>; 4] = Default::default();
            for (counter, out) in self.counters.iter().zip(&mut out) {
                let (mut size, mut count) = (0u32, 0u32);
                // SAFETY: a null buffer asks for the size.
                let status = unsafe {
                    PdhGetFormattedCounterArrayW(*counter, PDH_FMT_LARGE, &mut size, &mut count, std::ptr::null_mut())
                };
                if status != PDH_MORE_DATA || size == 0 {
                    continue;
                }
                // (8-byte aligned: the items hold 64-bit values.)
                let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
                let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                // SAFETY: a buffer of the size asked for.
                let status = unsafe { PdhGetFormattedCounterArrayW(*counter, PDH_FMT_LARGE, &mut size, &mut count, items) };
                if status != 0 {
                    continue;
                }
                for i in 0..count as usize {
                    // SAFETY: `count` items written into the buffer, their
                    // names terminated strings in it.
                    let item = unsafe { &*items.add(i) };
                    if item.FmtValue.CStatus != PDH_CSTATUS_VALID_DATA && item.FmtValue.CStatus != PDH_CSTATUS_NEW_DATA {
                        continue;
                    }
                    // SAFETY: PDH's terminated name in the buffer.
                    let name = unsafe { wide_str(item.szName.cast_const()) };
                    // SAFETY: asked for as a large value.
                    let value = unsafe { item.FmtValue.Anonymous.largeValue }.max(0) as u64;
                    out.push((name, value));
                }
            }
            Some(out)
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: the query opened in `open`.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    /// # Safety
    /// `p` is null or a terminated UTF-16 string.
    unsafe fn wide_str(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0;
        // SAFETY: terminated, as the caller says.
        while unsafe { *p.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` units read above.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
    }

    /// The file name of process `pid`'s program, if it can be asked.
    fn process_name(pid: u32) -> String {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        };
        // SAFETY: plain calls; the handle is closed below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return format!("pid {pid}");
        }
        let mut buffer = [0u16; 512];
        let mut len = buffer.len() as u32;
        // SAFETY: a buffer of `len` units.
        let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut len) } != 0;
        // SAFETY: opened above.
        unsafe { CloseHandle(handle) };
        if !ok {
            return format!("pid {pid}");
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        let name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned();
        format!("{name} ({pid})")
    }

    /// The process of the foreground window, if there is one.
    fn foreground_pid() -> Option<u32> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        // SAFETY: plain calls.
        let window = unsafe { GetForegroundWindow() };
        if window.is_null() {
            return None;
        }
        let mut pid = 0u32;
        // SAFETY: an out pointer to a live value.
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        (pid != 0).then_some(pid)
    }

    fn run() {
        let query = match Query::open() {
            Ok(query) => query,
            Err(status) => {
                tracing::info!(
                    "who uses the card (VICTORY_CARD_USERS): the system's GPU memory counters cannot be read here (PDH status {status:#x}); no lines"
                );
                return;
            }
        };
        let Some(&ours) = LUID.get() else { return };
        let me = std::process::id();
        loop {
            let asked: Vec<String> = {
                // Until asked, or 30 s on: a wake with nothing asked (a
                // spurious one, or a notify whose ask another look took)
                // waits on. (Each such wake was a line `every 30 s`: 462 of
                // them in the 6 minutes of the run of 2026-11-28 20:57.)
                let until = std::time::Instant::now() + EVERY;
                let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
                while asked.is_empty() {
                    let left = until.saturating_duration_since(std::time::Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    asked = WAKE.wait_timeout(asked, left).unwrap_or_else(|e| e.into_inner()).0;
                }
                std::mem::take(&mut *asked)
            };
            let why = if asked.is_empty() { "every 30 s".to_owned() } else { asked.join("; ") };
            let Some(counts) = query.sample() else { continue };
            tracing::info!("{}", line(&why, &counts, ours, me));
        }
    }

    /// On this PC: the counters are there and their names parse
    /// (`cargo test -p victory-gpu --lib cardusers -- --ignored --nocapture`).
    #[test]
    #[ignore = "reads this PC's GPU counters"]
    fn counters_are_read_here() {
        let query = Query::open().expect("PDH query");
        let counts = query.sample().expect("a sample");
        for (i, list) in counts.iter().enumerate() {
            let parsed = list.iter().filter(|(name, _)| parse_instance(name).is_some()).count();
            println!("counter {i}: {} instances, {parsed} parsed; e.g. {:?}", list.len(), list.first());
            assert_eq!(parsed, list.len());
        }
        assert!(!counts[2].is_empty(), "no adapter");
        // The adapter with the most of its own memory in use: the card.
        println!("adapters: {:?}", counts[2]);
        let busiest = counts[2].iter().max_by_key(|(_, v)| *v).unwrap();
        let luid = parse_instance(&busiest.0).unwrap().1;
        println!("{}", line("in a test", &counts, luid, std::process::id()));
        println!("foreground: {:?}", foreground_pid().map(process_name));
    }

    fn line(why: &str, counts: &[Vec<(String, u64)>; 4], ours: (u32, u32), me: u32) -> String {
        let mb = |b: u64| b >> 20;
        // By process and adapter: dedicated, shared.
        let mut by: BTreeMap<(u32, (u32, u32)), [u64; 2]> = BTreeMap::new();
        for (kind, list) in counts[..2].iter().enumerate() {
            for (name, value) in list {
                if let Some((Some(pid), luid)) = parse_instance(name) {
                    by.entry((pid, luid)).or_default()[kind] += value;
                }
            }
        }
        let mut adapter = [0u64; 2];
        for (kind, list) in counts[2..].iter().enumerate() {
            for (name, value) in list {
                if let Some((None, luid)) = parse_instance(name)
                    && luid == ours
                {
                    adapter[kind] += value;
                }
            }
        }
        let mine = by.get(&(me, ours)).copied().unwrap_or_default();
        let mut others: Vec<(u64, u64, u32)> =
            by.iter().filter(|&(&(pid, luid), _)| luid == ours && pid != me).map(|(&(pid, _), v)| (v[0], v[1], pid)).collect();
        others.sort_unstable_by(|a, b| b.cmp(a));
        let largest: Vec<String> = others
            .iter()
            .take(5)
            .filter(|o| o.0 >= 16 << 20)
            .map(|&(dedicated, _, pid)| format!("{} {} MB", process_name(pid), mb(dedicated)))
            .collect();
        let elsewhere: Vec<String> = by
            .iter()
            .filter(|&(&(pid, luid), v)| pid == me && luid != ours && (v[0] | v[1]) != 0)
            .map(|(&(_, luid), v)| format!("adapter {:#x}:{:#x} {} MB of its own memory, {} MB shared", luid.0, luid.1, mb(v[0]), mb(v[1])))
            .collect();
        let dxgi = match crate::host::host().and_then(|h| h.video_memory_groups()) {
            Some([own, shared]) => format!(
                "budget {} MB, in use {} MB (the PC's shared: budget {} MB, in use {} MB)",
                mb(own[0]),
                mb(own[1]),
                mb(shared[0]),
                mb(shared[1])
            ),
            // (Asked while the device is made, before the host is.)
            None => "not yet".to_owned(),
        };
        let foreground = match foreground_pid() {
            Some(pid) if pid == me => "ours".to_owned(),
            Some(pid) => format!("not ours: {}", process_name(pid)),
            None => "none".to_owned(),
        };
        format!(
            "who uses the card (VICTORY_CARD_USERS), {}: its own memory {} MB in use by all processes, {} MB of it ours, {} MB others' (the largest by their own counters, which also count what is not resident and what processes share: {}); \
             the PC's memory shared with it {} MB by all, {} MB ours; DXGI says to us: {}; \
             this process on other adapters: {}; the foreground window: {}",
            why,
            mb(adapter[0]),
            mb(mine[0]),
            mb(adapter[0].saturating_sub(mine[0])),
            if largest.is_empty() { "none of 16 MB or more".to_owned() } else { largest.join(", ") },
            mb(adapter[1]),
            mb(mine[1]),
            dxgi,
            if elsewhere.is_empty() { "none".to_owned() } else { elsewhere.join(", ") },
            foreground,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_give_the_process_and_the_adapter() {
        assert_eq!(parse_instance("pid_11168_luid_0x00000000_0x0000D3A4_phys_0"), Some((Some(11168), (0, 0xd3a4))));
        assert_eq!(parse_instance("luid_0x00000001_0x0000C2B5_phys_0"), Some((None, (1, 0xc2b5))));
        assert_eq!(parse_instance("pid_7_luid_0x00000000_0x0000D3A4_phys_0#1"), Some((Some(7), (0, 0xd3a4))));
        assert_eq!(parse_instance("_Total"), None);
        assert_eq!(parse_instance("pid_x_luid_0x00000000_0x0000D3A4_phys_0"), None);
    }
}
