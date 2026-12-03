//! `victory warm`: host pipelines made ahead of a run (`known_pipelines`), in
//! processes of their own: a compiler that crashes or hangs costs one pipeline.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use victory_hle::fallback;
use victory_hle::known_pipelines as known;

/// Pipelines a process makes before another takes its place: the compiler's
/// and the translations' memory goes with it.
const AT_ONCE: usize = 40;
/// A pipeline that takes longer is taken for one the compiler hangs on.
const LONGEST: Duration = Duration::from_secs(180);
/// Variants of one pipeline that may hang in the fallback pass before the
/// rest of its variants are given up untried.
const HUNG_VARIANTS_MOST: usize = 2;

/// As the runs count one that takes long.
const SLOW_MS: f64 = 1000.0;

/// A worker's exit code when it has no GPU device, or lost it
/// (`known::device_alive`): the driver takes only so many devices at once.
/// What it was given is made again, by fewer processes at once, and nothing
/// of it goes on the bad list.
const NO_DEVICE_EXIT: i32 = 75;
/// The reason [`child`] and [`library_child`] give for such a worker.
const NO_DEVICE_WHY: &str = "the worker process has no GPU device";
/// Tries of a process that finds no GPU device with no other running before
/// the pass gives up.
const NO_DEVICE_TRIES: u32 = 5;
/// The wait before such a batch is made again.
const NO_DEVICE_WAIT: Duration = Duration::from_secs(2);

fn folder() -> Result<PathBuf> {
    let cfg = victory_core::Config::load()?;
    let dir = cfg.cache_subdir("shaders")?.with_file_name("pipelines");
    // A fresh cache (a new PC, before any run recorded pipelines) has no
    // pipelines folder yet; warm writes its records there.
    std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    Ok(dir)
}

fn select_pipelines(
    keys: &[String],
    done: &HashSet<&str>,
    bad: &HashSet<String>,
    early: &HashSet<&str>,
    again: bool,
    used: bool,
    limit: Option<usize>,
) -> Vec<usize> {
    // Those earlier runs drew with first, the others in no order (by key).
    let mut all: Vec<usize> = (0..keys.len())
        .filter(|&n| {
            let key = keys[n].as_str();
            (again || !done.contains(key))
                && (again || !bad.contains(key))
                && (!used || early.contains(key))
        })
        .collect();
    all.sort_by_key(|&n| (!early.contains(keys[n].as_str()), &keys[n]));
    all.truncate(limit.unwrap_or(usize::MAX));
    all
}

/// What `victory warm` is asked to do.
pub struct Options {
    pub jobs: Option<usize>,
    pub limit: Option<usize>,
    pub again: bool,
    pub used: bool,
    /// Everything: the book's shaders into the store, every pipeline into
    /// the driver's cache and the host pipeline library, our own passes.
    pub all: bool,
    /// The library pass is left out.
    pub no_library: bool,
    pub these: Option<String>,
    pub library_these: Option<String>,
    /// With `these`: made from this translation variant (`victory_hle::fallback`).
    pub variant: Option<String>,
}

/// `progress <phase> <done> <total>`: the line the launcher follows (one
/// every so many, and the last).
fn progress(phase: &str, done: usize, total: usize) {
    println!("progress {phase} {done} {total}");
}

/// Whether a progress line is due after `done` of `total` (about every 1 %).
fn progress_due(done: usize, total: usize) -> bool {
    done == total || done.is_multiple_of((total / 100).max(50))
}

pub fn run(o: Options) -> Result<()> {
    let dir = folder()?;
    if let Some(these) = o.these {
        if let Some(tag) = &o.variant {
            let variant = fallback::Variant::parse(tag).with_context(|| format!("no translation variant {tag}"))?;
            fallback::force(variant);
        }
        return make(&dir, &these, false);
    }
    if let Some(these) = o.library_these {
        return make(&dir, &these, true);
    }
    let began = Instant::now();
    victory_hle::known_pipelines::use_translations(dir.with_file_name("shaders"));
    if o.all {
        translate_book(&dir, o.jobs)?;
    }
    let (jobs, limit, again, used) = (o.jobs, o.limit, o.again, o.used);
    let fingerprint = known::fingerprint();
    let done_file = dir.join("warm-done.txt");
    let bad_file = dir.join(known::WARM_BAD_FILE);
    let keys = known::keys(&dir);
    let listed = std::fs::read_to_string(&done_file).unwrap_or_default();
    let mut done: HashSet<&str> = HashSet::new();
    for line in listed.lines() {
        if let Some((of, key)) = line.split_once(' ')
            && of == fingerprint
        {
            done.insert(key);
        }
    }
    let bad: HashSet<String> = if known::bad_list_disabled() {
        HashSet::new()
    } else {
        let text = std::fs::read_to_string(&bad_file).unwrap_or_default();
        known::parse_bad_keys(&text, &fingerprint)
    };
    let early = std::fs::read_to_string(dir.join("early-pipelines.txt")).unwrap_or_default();
    let mut early: HashSet<&str> = early.lines().collect();
    // Pipelines runs with VICTORY_PREBUILT_ONLY met unbuilt go first too.
    let missed = std::fs::read_to_string(dir.join(victory_hle::prebuilt::MISSES_FILE)).unwrap_or_default();
    let missed = victory_hle::prebuilt::parse_misses(&missed);
    early.extend(missed.iter().filter(|(k, _)| *k == victory_hle::prebuilt::Kind::Pipeline).map(|(_, key)| key.as_str()));
    let all = select_pipelines(&keys, &done, &bad, &early, again, used, limit);
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let jobs = jobs.unwrap_or(cores * 2 / 3).max(1);
    println!(
        "{} pipelines known, {} made before ({fingerprint}), {} bad; {} to make, {jobs} processes",
        keys.len(),
        done.len(),
        bad.len(),
        all.len()
    );
    let state = Mutex::new((Vec::<f64>::new(), 0usize, 0usize));
    let done_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&done_file)?);
    // (Read back by the runs: these are made beside the others, not before.)
    let slow_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(dir.join("slow-pipelines.txt"))?);
    let bad_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&bad_file)?);
    run_batches(
        &all,
        jobs,
        start_worker,
        |n, ms, there| {
            if ms >= SLOW_MS {
                let _ = writeln!(lock(&slow_out), "\n{} {ms:.0}", keys[n]);
            }
            let mut state = lock(&state);
            state.0.push(ms);
            state.1 += usize::from(!there);
            let count = state.0.len();
            if count.is_multiple_of(1000) {
                println!("{count} of {}, {:.0} s", all.len(), began.elapsed().as_secs_f64());
            }
            if progress_due(count, all.len()) {
                progress("pipelines", count, all.len());
            }
            drop(state);
            let _ = writeln!(lock(&done_out), "{fingerprint} {}", keys[n]);
        },
        |n, why| {
            println!("pipeline {n} {}: {why}", keys[n]);
            let _ = writeln!(lock(&bad_out), "{}", known::format_bad_entry(&keys[n], &fingerprint, &why));
            lock(&state).2 += 1;
        },
    )?;
    let (mut times, refused, crashed) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times.get((times.len() as f64 * q) as usize).copied().unwrap_or(0.0);
    println!(
        "{} made in {:.0} s ({refused} have no host pipeline, {crashed} ended their process); ms each: median {:.1}, p90 {:.1}, p99 {:.1}, most {:.0}, sum {:.0} s",
        times.len(),
        began.elapsed().as_secs_f64(),
        at(0.5),
        at(0.9),
        at(0.99),
        times.last().copied().unwrap_or(0.0),
        times.iter().sum::<f64>() / 1e3
    );
    if !known::bad_list_disabled() {
        calm_pass(&keys, &bad_file, &done_file, &fingerprint, used.then_some(&early))?;
        fallback_pass(&dir, &keys, &bad_file, &fingerprint, used.then_some(&early))?;
    }
    if !o.no_library {
        // What the processes above left in the driver's cache goes into the
        // run's own pipeline library, from which a run loads it.
        // (Read again: the processes above may have found more.)
        let bad: HashSet<String> = if known::bad_list_disabled() {
            HashSet::new()
        } else {
            known::parse_bad_keys(&std::fs::read_to_string(&bad_file).unwrap_or_default(), &fingerprint)
        };
        // (One on the bad list that has a fallback is made from that.)
        let fallbacks = fallback::parse(&std::fs::read_to_string(dir.join(fallback::FILE)).unwrap_or_default(), &fingerprint);
        let scope: Vec<usize> = select_pipelines(&keys, &HashSet::new(), &HashSet::new(), &early, true, used, limit)
            .into_iter()
            .filter(|&n| again || !bad.contains(&keys[n]) || fallbacks.contains_key(&keys[n]))
            .collect();
        library_pass(&dir, &keys, &scope, &fingerprint, again)?;
    }
    if o.all {
        known::use_library(dir.clone());
        let (own, now, failed) = known::prebuild_own();
        println!("{own} passes of our own: {now} compiled now, {failed} do not compile, the others were stored");
        progress("own", own - failed, own);
    }
    if o.all {
        crate::verify::report(false)?;
    }
    Ok(())
}

/// The pipelines of the bad list worth a calm attempt
/// (`known::calm_candidates`) that the book holds, as its numbers; with
/// `only`, those of it alone (`--used`).
fn calm_scope(keys: &[String], bad_text: &str, fingerprint: &str, only: Option<&HashSet<&str>>) -> Vec<usize> {
    let wanted: HashSet<String> = known::calm_candidates(bad_text, fingerprint).into_iter().collect();
    (0..keys.len())
        .filter(|&n| wanted.contains(&keys[n]) && only.is_none_or(|o| o.contains(keys[n].as_str())))
        .collect()
}

/// The calm pass: each pipeline of the bad list not tried calmly yet under
/// this fingerprint is made again, in one process at a time, at the idle
/// priority, with nothing else compiling. Nearly all of the list comes from
/// the parallel pass above (as many processes as two thirds of the
/// processors, each compiling) or from a run, and the driver's compiler
/// does not crash on the same pipelines every time: on this PC the calm pass
/// took 42 of 46 entries off the list. (The 4 left crash every time; for
/// those the fallback pass tries other translations.) One made comes off
/// the list (a `cleared` line) and goes into the library with the others; one that
/// fails again stays on it, marked calm (`known::CALM`), and is not tried
/// calmly again under this fingerprint.
fn calm_pass(keys: &[String], bad_file: &Path, done_file: &Path, fingerprint: &str, only: Option<&HashSet<&str>>) -> Result<()> {
    let text = std::fs::read_to_string(bad_file).unwrap_or_default();
    let calm = calm_scope(keys, &text, fingerprint, only);
    if calm.is_empty() {
        return Ok(());
    }
    let began = Instant::now();
    println!("calm: {} pipelines on the bad list are made again, one process at a time", calm.len());
    let out = Mutex::new((
        std::fs::OpenOptions::new().create(true).append(true).open(bad_file)?,
        std::fs::OpenOptions::new().create(true).append(true).open(done_file)?,
    ));
    let state = Mutex::new((0usize, 0usize, 0usize));
    run_batches(
        &calm,
        1,
        start_worker,
        |n, ms, there| {
            let mut out = lock(&out);
            let why = format!("made in the calm pass in {ms:.0} ms{}", if there { "" } else { " (no host pipeline)" });
            let _ = writeln!(out.0, "{}", known::format_cleared_entry(&keys[n], fingerprint, &why));
            let _ = writeln!(out.1, "{fingerprint} {}", keys[n]);
            drop(out);
            let mut state = lock(&state);
            if there { state.0 += 1 } else { state.1 += 1 }
            progress("calm", state.0 + state.1 + state.2, calm.len());
        },
        |n, why| {
            println!("calm: pipeline {n} {}: {why}", keys[n]);
            let _ = writeln!(lock(&out).0, "{}", known::format_bad_entry(&keys[n], fingerprint, &format!("{} {why}", known::CALM)));
            let mut state = lock(&state);
            state.2 += 1;
            progress("calm", state.0 + state.1 + state.2, calm.len());
        },
    )?;
    let (made, none, failed) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "calm: {made} made and taken off the bad list, {none} without a host pipeline (off the list too: they do not crash), {failed} still end their process; {:.0} s",
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// The pipelines a fallback pass tries: those a calm attempt left on the bad
/// list (`known::calm_confirmed`) that the book holds, have no fallback yet
/// and have a variant not tried yet, as their numbers and that variant;
/// with `only`, those of it alone.
fn fallback_scope(
    keys: &[String],
    bad_text: &str,
    fallbacks_text: &str,
    fingerprint: &str,
    only: Option<&HashSet<&str>>,
) -> Vec<(usize, fallback::Variant)> {
    let confirmed = known::calm_confirmed(bad_text, fingerprint);
    let (made, failed) = fallback::parse_all(fallbacks_text, fingerprint);
    (0..keys.len())
        .filter(|&n| {
            let key = keys[n].as_str();
            confirmed.contains(key) && !made.contains_key(key) && only.is_none_or(|o| o.contains(key))
        })
        .filter_map(|n| fallback::next(failed.get(&keys[n]).map_or(&[][..], Vec::as_slice)).map(|v| (n, v)))
        .collect()
}

/// The fallback pass (`victory_hle::fallback`): each pipeline the driver's
/// compiler crashes on with nothing else compiling is made again, one
/// process at a time, from each translation variant in turn until one has
/// a host pipeline; that one is written to `fallbacks.txt` and the library
/// pass and the runs make the pipeline from it. A variant that crashes or
/// gets no host pipeline is noted as failed and not tried again under this
/// fingerprint.
fn fallback_pass(dir: &Path, keys: &[String], bad_file: &Path, fingerprint: &str, only: Option<&HashSet<&str>>) -> Result<()> {
    let bad_text = std::fs::read_to_string(bad_file).unwrap_or_default();
    let file = dir.join(fallback::FILE);
    let mut scope = fallback_scope(keys, &bad_text, &std::fs::read_to_string(&file).unwrap_or_default(), fingerprint, only);
    if scope.is_empty() {
        return Ok(());
    }
    let began = Instant::now();
    println!("fallback: {} pipelines the driver's compiler crashes on are made from other translations of their shaders", scope.len());
    let mut out = std::fs::OpenOptions::new().create(true).append(true).open(&file)?;
    let (mut found, mut none) = (0usize, 0usize);
    let total = scope.len();
    let mut no_device = 0;
    // Variants of each pipeline that hung (the compiler ran past `LONGEST`).
    let mut hung: HashMap<usize, usize> = HashMap::new();
    while let Some((n, variant)) = scope.pop() {
        let tag = variant.tag();
        let process = start_process(&["warm", "--these", &n.to_string(), "--variant", &tag])?;
        let mut there = false;
        let ended = child(process, |_, _, made| there = made)?;
        if ended.as_ref().is_some_and(|(_, why)| why == NO_DEVICE_WHY) {
            // Not the variant's fault: the same again.
            no_device += 1;
            if no_device >= NO_DEVICE_TRIES {
                anyhow::bail!("fallback: {NO_DEVICE_WHY}, {no_device} times in a row");
            }
            scope.push((n, variant));
            std::thread::sleep(NO_DEVICE_WAIT);
            continue;
        }
        no_device = 0;
        if ended.is_none() && there {
            writeln!(out, "{}", fallback::format(fingerprint, &keys[n], variant))?;
            println!("fallback: pipeline {n} {} is made from translation variant {tag}", keys[n]);
            found += 1;
        } else {
            writeln!(out, "{}", fallback::format_failed(fingerprint, &keys[n], variant))?;
            let why = ended.map_or_else(|| "no host pipeline".to_owned(), |(_, why)| why);
            println!("fallback: pipeline {n} {}, variant {tag}: {why}", keys[n]);
            out.flush()?;
            // Two variants that hung: the others are of the same shaders, and
            // the compiler hangs on them too (a friend's pre-build of
            // 2026-11-28: all 14 of one pipeline hung, 180 s each, 42
            // minutes). They are noted as failed, untried.
            if why.starts_with("hung") {
                let times = hung.entry(n).or_default();
                *times += 1;
                if *times >= HUNG_VARIANTS_MOST {
                    let mut left = 0;
                    loop {
                        let text = std::fs::read_to_string(&file).unwrap_or_default();
                        let Some(&(_, next)) = fallback_scope(&keys[n..=n], &bad_text, &text, fingerprint, None).first() else {
                            break;
                        };
                        writeln!(out, "{}", fallback::format_failed(fingerprint, &keys[n], next))?;
                        out.flush()?;
                        left += 1;
                    }
                    println!(
                        "fallback: pipeline {n} {}: {times} variants hung; the {left} left are not tried",
                        keys[n]
                    );
                    none += 1;
                    continue;
                }
            }
            // The next variant, if there is one.
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            match fallback_scope(&keys[n..=n], &bad_text, &text, fingerprint, None).first() {
                Some(&(_, next)) => scope.push((n, next)),
                None => none += 1,
            }
            continue;
        }
        progress("fallback", found + none, total);
    }
    progress("fallback", total, total);
    println!(
        "fallback: {found} made from another translation, {none} with no variant that works; {:.0} s",
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// `warm --all`: every container the book holds translated into the store
/// (what a run would translate at a pipeline's first use), on `jobs` threads.
fn translate_book(dir: &Path, jobs: Option<usize>) -> Result<()> {
    let began = Instant::now();
    let total = known::shader_hashes(dir).len();
    let threads = jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())).max(1);
    let (done, there, failed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    known::shaders(dir, 512, |batch| {
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads.min(batch.len()) {
                s.spawn(|| {
                    while let Some(bytes) = batch.get(next.fetch_add(1, Ordering::Relaxed)) {
                        match victory_hle::modules::d3d12x::precompile(bytes) {
                            Ok(true) => there.fetch_add(1, Ordering::Relaxed),
                            Ok(false) => 0,
                            Err(_) => failed.fetch_add(1, Ordering::Relaxed),
                        };
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if progress_due(n, total) {
                            progress("shaders", n, total);
                        }
                    }
                });
            }
        });
    });
    let (done, there, failed) = (done.into_inner(), there.into_inner(), failed.into_inner());
    println!(
        "{done} shaders of the book: {there} in the store already, {} translated now, {failed} do not translate; {:.0} s",
        done - there - failed,
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Pipelines a library process makes before it saves the library and
/// another takes its place.
const LIBRARY_AT_ONCE: usize = 2000;

/// The library pass: those of `scope` not in the host pipeline library yet
/// (by `prebuilt-pipelines.txt`) are made in one process at a time with the
/// library on, so that a run loads them instead of asking the driver. A
/// process saves the library when its share is made; what a process that
/// ended early made is made again by the next, and the pipeline it was
/// making is listed as bad.
fn library_pass(dir: &Path, keys: &[String], scope: &[usize], fingerprint: &str, again: bool) -> Result<()> {
    use victory_hle::prebuilt::{PREBUILT_FILE, format_prebuilt, parse_prebuilt, parse_prebuilt_none};
    let began = Instant::now();
    let listed = std::fs::read_to_string(dir.join(PREBUILT_FILE)).unwrap_or_default();
    let (made, none) = (parse_prebuilt(&listed, fingerprint), parse_prebuilt_none(&listed, fingerprint));
    let library = known::library_bytes(dir);
    let mut todo: Vec<usize> = scope
        .iter()
        .copied()
        .filter(|&n| again || library == 0 || !(made.contains(keys[n].as_str()) || none.contains(keys[n].as_str())))
        .collect();
    let total = todo.len();
    println!("library: {} pipelines in scope, {} prebuilt before ({fingerprint}); {total} to put into the host pipeline library", scope.len(), made.len());
    let mut out = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(PREBUILT_FILE))?;
    let mut bad_out = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(known::WARM_BAD_FILE))?;
    let (mut stored, mut absent, mut crashed) = (0usize, 0usize, 0usize);
    let mut no_device = 0;
    while !todo.is_empty() {
        let chunk: Vec<usize> = todo.iter().copied().take(LIBRARY_AT_ONCE).collect();
        let list: Vec<String> = chunk.iter().map(usize::to_string).collect();
        let process = start_process(&["warm", "--library-these", &list.join(",")])?;
        let outcome = library_child(process)?;
        if outcome.no_device {
            // One process at a time: nothing else holds a device of ours.
            no_device += 1;
            if no_device >= NO_DEVICE_TRIES {
                anyhow::bail!("library: {NO_DEVICE_WHY}, {no_device} times in a row");
            }
            println!("library: {NO_DEVICE_WHY}; made again");
            std::thread::sleep(NO_DEVICE_WAIT);
            continue;
        }
        no_device = 0;
        let committed: HashSet<usize> = outcome.saved.iter().map(|&(n, _)| n).collect();
        for &(n, there) in &outcome.saved {
            writeln!(out, "{}", format_prebuilt(fingerprint, &keys[n], there))?;
            if there { stored += 1 } else { absent += 1 }
        }
        let mut drop_too = HashSet::new();
        if let Some((n, why)) = outcome.failed {
            println!("library: pipeline {n} {}: {why}", keys[n]);
            // One process at a time: as calm as the calm pass.
            writeln!(bad_out, "{}", known::format_bad_entry(&keys[n], fingerprint, &format!("{} library pass: {why}", known::CALM)))?;
            crashed += 1;
            drop_too.insert(n);
        } else if committed.is_empty() {
            anyhow::bail!("a library process made nothing and gave no reason");
        }
        todo.retain(|n| !committed.contains(n) && !drop_too.contains(n));
        progress("library", total - todo.len(), total);
    }
    println!(
        "library: {stored} put into the host pipeline library, {absent} have no host pipeline, {crashed} ended their process; {:.0} s, library {} bytes",
        began.elapsed().as_secs_f64(),
        known::library_bytes(dir)
    );
    Ok(())
}

/// What a library process did: the pipelines it made and saved (and whether
/// each has a host pipeline), and the one it ended on, if it ended early.
struct LibraryOutcome {
    saved: Vec<(usize, bool)>,
    failed: Option<(usize, String)>,
    /// It had no GPU device, or lost it ([`NO_DEVICE_EXIT`]): nothing is
    /// saved and nothing failed; its share is made again.
    no_device: bool,
}

fn library_child(mut process: Child) -> Result<LibraryOutcome> {
    let Some(out) = process.stdout.take() else {
        let _ = process.kill();
        let _ = process.wait();
        anyhow::bail!("library process stdout unavailable");
    };
    let process = Mutex::new(process);
    let (heard, over, hung) = (Mutex::new(Instant::now()), AtomicBool::new(false), AtomicBool::new(false));
    let mut lines = Vec::new();
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                if lock(&heard).elapsed() > LONGEST {
                    hung.store(true, Ordering::Relaxed);
                    let _ = lock(&process).kill();
                    return;
                }
            }
        });
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            *lock(&heard) = Instant::now();
            lines.push(line);
        }
        over.store(true, Ordering::Relaxed);
    });
    let status = lock(&process).wait();
    let well = status.as_ref().is_ok_and(|s| s.success());
    let why = exit_why(&status, hung.load(Ordering::Relaxed));
    Ok(library_outcome(&lines, well, why))
}

/// Reads a library process's lines: `at <n>` before each pipeline, `made <n>
/// <ms> <0|1>` after it, `saved` once the library is written. Only what was
/// made before `saved` is in the library; a process that ended without
/// `saved` names the pipeline it was at (the last `at` without its `made`).
fn library_outcome(lines: &[String], well: bool, why: String) -> LibraryOutcome {
    let (mut made, mut saved, mut at) = (Vec::new(), Vec::new(), None);
    for line in lines {
        let mut words = line.split(' ');
        match words.next() {
            Some("at") => at = words.next().and_then(|n| n.parse::<usize>().ok()),
            Some("made") => {
                if let (Some(n), Some(_), Some(there)) = (words.next().and_then(|n| n.parse().ok()), words.next(), words.next()) {
                    made.push((n, there == "1"));
                    at = None;
                }
            }
            Some("saved") => saved.append(&mut made),
            _ => {}
        }
    }
    let no_device = !well && why == NO_DEVICE_WHY;
    let failed = if no_device || (well && at.is_none()) {
        None
    } else {
        // A process that ended well without saving is taken as failing on
        // nothing in particular: what it made is made again.
        at.map(|n| (n, why))
    };
    LibraryOutcome { saved, failed, no_device }
}

fn start_process(args: &[&str]) -> Result<Child> {
    use std::os::windows::process::CommandExt;
    const IDLE_PRIORITY_CLASS: u32 = 0x40;
    let exe = std::env::current_exe().context("could not locate the warm worker executable")?;
    Command::new(&exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(IDLE_PRIORITY_CLASS)
        .spawn()
        .with_context(|| format!("could not spawn {}", exe.display()))
}

fn run_batches(
    all: &[usize],
    jobs: usize,
    start: impl Fn(&[usize]) -> Result<Child> + Sync,
    each: impl Fn(usize, f64, bool) + Sync,
    bad: impl Fn(usize, String) + Sync,
) -> Result<()> {
    let chunks: Vec<&[usize]> = all.chunks(AT_ONCE).collect();
    let next = AtomicUsize::new(0);
    // Stop launching workers after a setup failure. In-flight workers can still report.
    let failure = OnceLock::new();
    // Processes at once: `jobs`, fewer once one finds no GPU device with
    // others running (the driver takes only so many devices), and one more
    // again after twice as many have ended well as run at once.
    let (allowed, running) = (AtomicUsize::new(jobs.max(1)), AtomicUsize::new(0));
    let well_since = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..jobs.min(chunks.len()) {
            s.spawn(|| {
                while let Some(&chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let mut rest = chunk;
                    let mut alone = 0;
                    while !rest.is_empty() {
                        if failure.get().is_some() {
                            return;
                        }
                        let others_then = take_place(&running, &allowed);
                        let outcome = start(rest)
                            .context("could not start warm worker")
                            .and_then(|process| child(process, &each));
                        // Those still running as it ended: when 21 start
                        // at once, one refused its device counted only the
                        // few that had started before it.
                        let others = running.fetch_sub(1, Ordering::SeqCst) - 1;
                        match outcome {
                            Ok(Some((made, why))) if why == NO_DEVICE_WHY => {
                                // What it made counts; the rest is made again.
                                rest = &rest[made.min(rest.len())..];
                                well_since.store(0, Ordering::SeqCst);
                                if others == 0 && others_then == 0 {
                                    alone += 1;
                                    if alone >= NO_DEVICE_TRIES {
                                        let _ = failure.set(anyhow::anyhow!("{NO_DEVICE_WHY}, even with no other running"));
                                        return;
                                    }
                                } else {
                                    let cut = others.max(1);
                                    let was = allowed.fetch_min(cut, Ordering::SeqCst);
                                    if cut < was {
                                        println!(
                                            "the GPU's driver gave no device to a worker process with {others} others running: \
                                             {cut} at once for now, not {was}"
                                        );
                                    }
                                }
                                std::thread::sleep(NO_DEVICE_WAIT);
                            }
                            Ok(Some((made, why))) => {
                                let remaining = &rest[made.min(rest.len())..];
                                let Some((&n, after)) = remaining.split_first() else {
                                    break;
                                };
                                bad(n, why);
                                rest = after;
                            }
                            Ok(None) => {
                                grow(&allowed, &well_since, jobs);
                                break;
                            }
                            Err(error) => {
                                let _ = failure.set(error);
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    failure.into_inner().map_or(Ok(()), Err)
}

/// After a worker ended well: one more at once (up to `jobs`) when twice as
/// many as run at once have ended well since the last cut or growth.
fn grow(allowed: &AtomicUsize, well_since: &AtomicUsize, jobs: usize) {
    let now = allowed.load(Ordering::SeqCst);
    if now >= jobs {
        return;
    }
    if well_since.fetch_add(1, Ordering::SeqCst) + 1 >= 2 * now {
        well_since.store(0, Ordering::SeqCst);
        let _ = allowed.compare_exchange(now, now + 1, Ordering::SeqCst, Ordering::SeqCst);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn start_worker(these: &[usize]) -> Result<Child> {
    use std::os::windows::process::CommandExt;
    const IDLE_PRIORITY_CLASS: u32 = 0x40;
    let exe = std::env::current_exe().context("could not locate the warm worker executable")?;
    let list: Vec<String> = these.iter().map(usize::to_string).collect();
    Command::new(&exe)
        .args(["warm", "--these", &list.join(",")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(IDLE_PRIORITY_CLASS)
        .spawn()
        .with_context(|| format!("could not spawn {}", exe.display()))
}

/// On abnormal exit, return the number of reports before the failure and the exit reason.
fn child(mut process: Child, mut each: impl FnMut(usize, f64, bool)) -> Result<Option<(usize, String)>> {
    let Some(out) = process.stdout.take() else {
        let _ = process.kill();
        process.wait().context("warm worker stdout unavailable, failed to reap worker")?;
        anyhow::bail!("warm worker stdout unavailable");
    };
    let process = Mutex::new(process);
    let (heard, over) = (Mutex::new(Instant::now()), AtomicBool::new(false));
    let hung = AtomicBool::new(false);
    let mut made = 0;
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                if lock(&heard).elapsed() > LONGEST {
                    hung.store(true, Ordering::Relaxed);
                    let _ = lock(&process).kill();
                    return;
                }
            }
        });
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            *lock(&heard) = Instant::now();
            let mut words = line.split(' ');
            if words.next() == Some("made")
                && let (Some(n), Some(ms), Some(there)) = (words.next(), words.next(), words.next())
                && let (Ok(n), Ok(ms)) = (n.parse(), ms.parse())
            {
                made += 1;
                each(n, ms, there == "1");
            }
        }
        over.store(true, Ordering::Relaxed);
    });
    let status = lock(&process).wait();
    let well = status.as_ref().is_ok_and(|s| s.success());
    if well {
        return Ok(None);
    }
    Ok(Some((made, exit_why(&status, hung.load(Ordering::Relaxed)))))
}

/// Why a worker that did not end well ended.
fn exit_why(status: &std::io::Result<std::process::ExitStatus>, hung: bool) -> String {
    if hung {
        format!("hung for {} s", LONGEST.as_secs())
    } else if status.as_ref().is_ok_and(|s| s.code() == Some(NO_DEVICE_EXIT)) {
        NO_DEVICE_WHY.to_owned()
    } else {
        status.as_ref().map_or_else(|e| e.to_string(), |s| format!("{s}"))
    }
}

/// Takes a place for one more worker process, once fewer than `allowed`
/// run: how many others run then.
fn take_place(running: &AtomicUsize, allowed: &AtomicUsize) -> usize {
    loop {
        let now = running.load(Ordering::SeqCst);
        if now < allowed.load(Ordering::SeqCst)
            && running.compare_exchange(now, now + 1, Ordering::SeqCst, Ordering::SeqCst).is_ok()
        {
            return now;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What such a process does; with `library`, into the host pipeline library
/// too, which it saves at the end (`saved`).
fn make(dir: &Path, these: &str, library: bool) -> Result<()> {
    let these: Vec<usize> = these.split(',').map(|n| n.parse().context("--these")).collect::<Result<_>>()?;
    let cfg = victory_core::Config::load()?;
    victory_hle::known_pipelines::use_translations(cfg.cache_subdir("shaders")?);
    if library {
        known::use_library(dir.to_path_buf());
    }
    let mut out = std::io::stdout();
    let finished = known::make(dir, &these, |n, came| {
        let told = match came {
            None => writeln!(out, "at {n}"),
            Some((ms, there)) => writeln!(out, "made {n} {ms:.2} {}", u8::from(there)),
        };
        if told.and_then(|()| out.flush()).is_err() {
            // Whoever asked is gone.
            std::process::exit(1);
        }
    });
    if !finished {
        // (Nothing saved: what this one made is made again by another.)
        let _ = writeln!(out, "no-device");
        let _ = out.flush();
        std::process::exit(NO_DEVICE_EXIT);
    }
    if library {
        known::save_library();
        let _ = writeln!(out, "saved");
    }
    // Without what a run's end does (nothing to save, the host's threads).
    let _ = out.flush();
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;

    fn fake_child(script: &str, stdout: Stdio) -> Result<Child> {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        Ok(Command::new(cmd)
            .args(["/d", "/c"])
            .raw_arg(script)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::null())
            .spawn()?)
    }

    #[test]
    fn missing_executable_leaves_the_batch_pending() {
        let missing = std::env::temp_dir().join(format!("victory-missing-worker-{}.exe", std::process::id()));
        assert!(!missing.try_exists().unwrap());
        let starts = AtomicUsize::new(0);
        let done = Mutex::new(Vec::new());
        let bad = Mutex::new(Vec::new());
        let result = run_batches(
            &[7, 8, 9],
            1,
            |_| {
                starts.fetch_add(1, Ordering::Relaxed);
                Ok(Command::new(&missing).spawn()?)
            },
            |n, _, _| lock(&done).push(n),
            |n, _| lock(&bad).push(n),
        );
        assert_eq!(starts.load(Ordering::Relaxed), 1);
        assert!(lock(&done).is_empty());
        assert!(lock(&bad).is_empty());
        let error = result.unwrap_err();
        assert!(error.to_string().contains("start warm worker"));
        assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn missing_stdout_is_a_startup_failure() {
        let error = run_batches(
            &[1, 2],
            1,
            |_| fake_child("exit /b 0", Stdio::null()),
            |_, _, _| panic!("unexpected completion"),
            |_, _| panic!("unexpected bad pipeline"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("stdout"));
    }

    #[test]
    fn worker_exit_records_the_failed_pipeline_and_resumes() {
        let done = Mutex::new(Vec::new());
        let bad = Mutex::new(Vec::new());
        run_batches(
            &[7, 8, 9],
            1,
            |rest| match rest {
                [7, 8, 9] => fake_child("echo made 7 3.5 1&exit /b 7", Stdio::piped()),
                [9] => fake_child("echo made 9 2.0 0", Stdio::piped()),
                _ => panic!("unexpected batch {rest:?}"),
            },
            |n, ms, there| lock(&done).push((n, ms, there)),
            |n, why| lock(&bad).push((n, why)),
        )
        .unwrap();
        assert_eq!(*lock(&done), [(7, 3.5, true), (9, 2.0, false)]);
        let bad = lock(&bad);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, 8);
        assert!(!bad[0].1.is_empty());
    }

    #[test]
    fn startup_failure_preserves_another_workers_completion() {
        // Hold the failed start until its peer has reported the only key in its chunk.
        let keys: Vec<_> = (0..=AT_ONCE).collect();
        let (confirmed, received) = std::sync::mpsc::channel();
        let received = Mutex::new(received);
        let error = run_batches(
            &keys,
            2,
            |chunk| {
                if chunk[0] == 0 {
                    assert_eq!(lock(&received).recv_timeout(Duration::from_secs(5)).unwrap(), AT_ONCE);
                    anyhow::bail!("worker unavailable")
                }
                fake_child(&format!("echo made {AT_ONCE} 1 1"), Stdio::piped())
            },
            |n, _, _| confirmed.send(n).unwrap(),
            |_, _| panic!("unexpected bad pipeline"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("worker unavailable"));
    }

    #[test]
    fn a_worker_with_no_device_is_made_again_by_fewer_at_once() {
        // Two chunks, two at once: the second process to start finds no
        // device (with one other running) once, after making its first.
        let keys: Vec<_> = (0..2 * AT_ONCE).collect();
        let second = AT_ONCE;
        let refused = AtomicBool::new(false);
        let done = Mutex::new(Vec::new());
        run_batches(
            &keys,
            2,
            |rest| {
                if rest[0] == second && !refused.swap(true, Ordering::SeqCst) {
                    // Hold until the other is surely running.
                    std::thread::sleep(Duration::from_millis(200));
                    return fake_child(&format!("echo made {second} 1 1&exit /b {NO_DEVICE_EXIT}"), Stdio::piped());
                }
                if rest[0] == 0 {
                    std::thread::sleep(Duration::from_millis(400));
                }
                let made: Vec<String> = rest.iter().map(|n| format!("echo made {n} 1 1")).collect();
                fake_child(&made.join("&"), Stdio::piped())
            },
            |n, _, there| {
                assert!(there);
                lock(&done).push(n);
            },
            |n, why| panic!("pipeline {n} went on the bad list: {why}"),
        )
        .unwrap();
        let mut done = lock(&done).clone();
        done.sort_unstable();
        // Each once: the one made before the device went is not made again.
        assert_eq!(done, keys);
    }

    #[test]
    fn the_processes_at_once_grow_back_after_ending_well() {
        let (allowed, well) = (AtomicUsize::new(3), AtomicUsize::new(0));
        // Six (twice three) ended well: one more.
        for _ in 0..5 {
            grow(&allowed, &well, 21);
        }
        assert_eq!(allowed.load(Ordering::SeqCst), 3);
        grow(&allowed, &well, 21);
        assert_eq!(allowed.load(Ordering::SeqCst), 4);
        // Never past what was asked.
        let (allowed, well) = (AtomicUsize::new(21), AtomicUsize::new(0));
        for _ in 0..100 {
            grow(&allowed, &well, 21);
        }
        assert_eq!(allowed.load(Ordering::SeqCst), 21);
    }

    #[test]
    fn a_worker_with_no_device_alone_ends_the_pass() {
        let error = run_batches(
            &[1, 2],
            1,
            |_| fake_child(&format!("exit /b {NO_DEVICE_EXIT}"), Stdio::piped()),
            |_, _, _| panic!("unexpected completion"),
            |_, _| panic!("unexpected bad pipeline"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("no GPU device"));
    }

    #[test]
    fn a_library_process_with_no_device_blames_nothing() {
        let o = library_outcome(&lines("at 4\nmade 4 1.0 1\nat 7\nno-device"), false, NO_DEVICE_WHY.into());
        assert!(o.no_device && o.saved.is_empty() && o.failed.is_none());
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_library_process_commits_only_what_it_saved() {
        // Well ended and saved: everything made counts.
        let o = library_outcome(&lines("at 4\nmade 4 1.0 1\nat 7\nmade 7 2.0 0\nsaved"), true, String::new());
        assert_eq!(o.saved, [(4, true), (7, false)]);
        assert!(o.failed.is_none());
        // Ended inside a compile: nothing was saved, the one it was at is bad.
        let o = library_outcome(&lines("at 4\nmade 4 1.0 1\nat 7"), false, "exit code: 0xc0000005".into());
        assert!(o.saved.is_empty());
        assert_eq!(o.failed, Some((7, "exit code: 0xc0000005".to_owned())));
        // Ended after its last pipeline but before saving: none is to blame.
        let o = library_outcome(&lines("at 4\nmade 4 1.0 1"), false, "killed".into());
        assert!(o.saved.is_empty() && o.failed.is_none());
        // Noise is ignored.
        let o = library_outcome(&lines("hello\nmade x\nat y\nsaved"), true, String::new());
        assert!(o.saved.is_empty() && o.failed.is_none());
    }

    #[test]
    fn the_calm_pass_takes_the_books_bad_entries_not_tried_calmly() {
        let fp = "1111111111111111";
        let k = |c: char| c.to_string().repeat(32);
        let keys = vec![k('0'), k('1'), k('2'), k('3'), k('4')];
        let text = [
            format!("{} exit code: 0xc0000005", k('1')),
            known::format_bad_entry(&k('2'), fp, "exit code: 0xc0000005"),
            known::format_bad_entry(&k('3'), fp, &format!("{} exit code: 0xc0000005", known::CALM)),
            known::format_bad_entry(&k('4'), fp, "exit code: 0xc0000005"),
            known::format_cleared_entry(&k('4'), fp, "made in a run"),
            known::format_bad_entry(&k('9'), fp, "not in the book"),
        ]
        .join("\n");
        assert_eq!(calm_scope(&keys, &text, fp, None), vec![1, 2]);
        let k2 = k('2');
        let used = HashSet::from([k2.as_str()]);
        assert_eq!(calm_scope(&keys, &text, fp, Some(&used)), vec![2]);
        // What the pass writes takes them off the list, or keeps them on it
        // and out of the next calm pass.
        let after = format!(
            "{text}\n{}\n{}",
            known::format_cleared_entry(&k('1'), fp, "made in the calm pass in 40 ms"),
            known::format_bad_entry(&k('2'), fp, &format!("{} exit code: 0xc0000005", known::CALM))
        );
        assert!(calm_scope(&keys, &after, fp, None).is_empty());
        assert_eq!(known::parse_bad_keys(&after, fp), HashSet::from([k('2'), k('3'), k('9')]));
    }

    #[test]
    fn the_fallback_pass_takes_calm_crashes_without_a_fallback() {
        let fp = "1111111111111111";
        let k = |c: char| c.to_string().repeat(32);
        let keys = vec![k('0'), k('1'), k('2'), k('3')];
        let bad = [
            known::format_bad_entry(&k('1'), fp, &format!("{} exit code: 0xc0000005", known::CALM)),
            known::format_bad_entry(&k('2'), fp, &format!("{} exit code: 0xc0000005", known::CALM)),
            known::format_bad_entry(&k('3'), fp, "exit code: 0xc0000005"),
        ]
        .join("\n");
        let first = fallback::Variant::ALL[0];
        // 1 and 2 crashed calmly; 3 is for the calm pass first.
        assert_eq!(fallback_scope(&keys, &bad, "", fp, None), vec![(1, first), (2, first)]);
        // 1 has its fallback; 2's first variant failed: the next one.
        let made = [fallback::format(fp, &k('1'), first), fallback::format_failed(fp, &k('2'), first)].join("\n");
        let expect: Vec<_> = fallback::next(&[first]).map(|v| (2, v)).into_iter().collect();
        assert_eq!(fallback_scope(&keys, &bad, &made, fp, None), expect);
        // Every variant failed: nothing left to try.
        let all: Vec<String> = fallback::Variant::ALL.iter().map(|&v| fallback::format_failed(fp, &k('2'), v)).collect();
        let k2 = k('2');
        assert_eq!(fallback_scope(&keys, &bad, &all.join("\n"), fp, Some(&HashSet::from([k2.as_str()]))), vec![]);
    }

    #[test]
    fn progress_is_told_about_every_percent_and_at_the_end() {
        assert!(progress_due(10, 10));
        assert!(!progress_due(1, 10));
        assert!(!progress_due(50, 10_000) && progress_due(100, 10_000));
        assert!(progress_due(50, 200) && !progress_due(51, 200));
    }

    #[test]
    fn select_pipelines_skips_current_bad_and_retries_on_again_or_new_fingerprint() {
        let hex_key = |c: char| c.to_string().repeat(32);
        let (k_done, k_bad_current, k_bad_old, k_legacy_bad, k_fresh) = (
            hex_key('0'),
            hex_key('1'),
            hex_key('2'),
            hex_key('3'),
            hex_key('4'),
        );
        let keys = vec![
            k_done.clone(),
            k_bad_current.clone(),
            k_bad_old.clone(),
            k_legacy_bad.clone(),
            k_fresh.clone(),
        ];
        let done = HashSet::from([k_done.as_str()]);
        let early = HashSet::from([k_bad_current.as_str(), k_fresh.as_str()]);
        let current_entry = known::format_bad_entry(&k_bad_current, "1111111111111111", "exit code: 0xc0000005");
        assert_eq!(current_entry.split(' ').next(), Some(k_bad_current.as_str()));
        let old_entry = known::format_bad_entry(&k_bad_old, "0000000000000000", "hung for 180 s");
        let bad_text = format!(
            "# comment\n\
             {current_entry}\n\
             {old_entry}\n\
             {k_legacy_bad} legacy crash\n"
        );
        let bad = known::parse_bad_keys(&bad_text, "1111111111111111");
        assert_eq!(bad, HashSet::from([k_bad_current.clone(), k_legacy_bad]));

        // Early non-done/non-bad first (k_fresh = 4), then stale-fingerprint k_bad_old (2).
        assert_eq!(select_pipelines(&keys, &done, &bad, &early, false, false, None), vec![4, 2]);
        // --again retries done and bad pipelines (early indices 1, 4 first, then 0, 2, 3).
        assert_eq!(select_pipelines(&keys, &done, &bad, &early, true, false, None), vec![1, 4, 0, 2, 3]);
        assert_eq!(select_pipelines(&keys, &done, &bad, &early, true, true, None), vec![1, 4]);
        // Simulating VICTORY_WARM_BAD=0 clears bad while still honoring done.
        assert_eq!(
            select_pipelines(&keys, &done, &HashSet::new(), &early, false, false, None),
            vec![1, 4, 2, 3]
        );
    }
}
