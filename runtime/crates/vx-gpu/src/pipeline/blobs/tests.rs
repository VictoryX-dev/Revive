use std::cell::RefCell;
use std::fs;

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

use super::*;

const PSO: &str = "0123456789abcdef0123456789abcdef";
const A: WindowsIdentity = WindowsIdentity {
    adapter: [0xA1; 32],
    driver: 10,
    pix: false,
};
const BLOB_A: &[u8] = b"driver blob made by A";
const BLOB_B: &[u8] = b"driver blob made by B";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        // The clock alone is not enough: tests that start on other threads
        // in the same tick got one folder, and the first to end deleted it
        // under the others (a blob read back as compiled). The count makes
        // each name this process's own.
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("vx-pso-test-{}-{nonce}-{seq}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Tests run on many threads, and each `Scratch` has to be its own: two
/// tests that start in the same clock tick must not share (and then delete)
/// one folder.
#[test]
fn scratch_folders_made_at_once_on_many_threads_are_all_different() {
    const THREADS: usize = 16;
    for _ in 0..50 {
        let start = std::sync::Barrier::new(THREADS);
        let paths: Vec<PathBuf> = std::thread::scope(|s| {
            let made: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        let scratch = Scratch::new();
                        let path = scratch.0.clone();
                        std::mem::forget(scratch);
                        path
                    })
                })
                .collect();
            made.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        for path in &unique {
            let _ = fs::remove_dir_all(path);
        }
        assert_eq!(unique.len(), paths.len(), "two scratch folders got one name");
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call<T> {
    Accepted(T),
    Rejected(T),
    Compiled,
}

#[derive(Default)]
struct Driver(RefCell<Vec<Call<Vec<u8>>>>);

impl Driver {
    fn request(&self, store: &Store, own: &[u8], warmup: bool) -> bool {
        let (result, skipped) = unless_on_disk(warmup, || {
            pipeline_in(
                Some(store),
                PSO,
                "graphics",
                |cached| {
                    let mut calls = self.0.borrow_mut();
                    match cached {
                        Some(cached) if cached == own => {
                            calls.push(Call::Accepted(cached.to_vec()))
                        }
                        Some(cached) => {
                            calls.push(Call::Rejected(cached.to_vec()));
                            return Err(E_INVALIDARG.into());
                        }
                        None => calls.push(Call::Compiled),
                    }
                    Ok(Arc::<[u8]>::from(own))
                },
                |pso| Ok(pso.clone()),
            )
        });
        if skipped {
            assert_eq!(result.unwrap_err().code(), E_ABORT);
        } else {
            assert_eq!(&*result.unwrap(), own);
        }
        skipped
    }

    fn assert_calls(&self, expected: &[Call<&[u8]>]) {
        let calls = self.0.take();
        let actual: Vec<_> = calls
            .iter()
            .map(|call| match call {
                Call::Accepted(blob) => Call::Accepted(blob.as_slice()),
                Call::Rejected(blob) => Call::Rejected(blob.as_slice()),
                Call::Compiled => Call::Compiled,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

/// The in-process retention cap tests give their stores: the default's,
/// whatever `REVIVE_PIPELINE_BLOBS_MEMORY_MB` says in the environment.
const CAP: u64 = RETAINED_MB_DEFAULT << 20;

fn disk(root: &Path, identity: WindowsIdentity) -> Store {
    Store::new(root, Scope::NativeWindows(Some(identity)), CAP)
}

fn entry(store: &Store) -> PathBuf {
    path_of(store.entries.as_deref().unwrap(), PSO)
}

fn await_persistence(store: &Store, blob: &[u8]) {
    let dir = store.entries.as_deref().unwrap();
    let began = Instant::now();
    loop {
        let queued = store
            .pending
            .lock()
            .contains_key(PSO);
        if !queued {
            let reopened = pack::Pack::open(dir.to_path_buf());
            if matches!(reopened.read(PSO), Found::Blob(actual) if actual.as_ref() == blob) {
                break;
            }
        }
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "entry did not reach disk: {dir:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips() {
    use super::super::make::Pending;

    let scratch = Scratch::new();
    let driver = Driver::default();
    let first_run = disk(&scratch.0, A);
    assert!(!driver.request(&first_run, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&first_run, BLOB_A);
    drop(first_run);

    let store = disk(&scratch.0, A);
    let default = Pending::new(Vec::new(), None);
    assert!(driver.request(&store, BLOB_A, default.needs_blob_only(false)));
    driver.assert_calls(&[]);
    assert!(default.release_if_unasked(false));

    let resident = Pending::new(Vec::new(), None);
    assert!(!driver.request(&store, BLOB_A, resident.needs_blob_only(true)));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert!(!resident.release_if_unasked(true));
}

fn a_b_a(identity_b: WindowsIdentity) {
    let scratch = Scratch::new();
    let driver = Driver::default();

    let a = disk(&scratch.0, A);
    assert!(
        !driver.request(&a, BLOB_A, true),
        "A's initial warmup must miss"
    );
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let b = disk(&scratch.0, identity_b);
    assert!(
        !b.on_disk(PSO),
        "A's on-disk blob must not be a warmup hit for B"
    );
    assert!(!driver.request(&b, BLOB_B, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&b, BLOB_B);
    drop(b);

    // Reopen with empty in-memory queues. Both entries must survive on disk.
    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    for (store, blob) in [(&a, BLOB_A), (&b, BLOB_B)] {
        assert!(
            driver.request(store, blob, true),
            "warmup must find this configuration's file"
        );
        driver.assert_calls(&[]);
        assert!(!driver.request(store, blob, false));
        driver.assert_calls(&[Call::Accepted(blob)]);
    }
}

#[test]
fn adapter_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        adapter: [0xB2; 32],
        ..A
    });
}

#[test]
fn driver_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { driver: 20, ..A });
}

#[test]
fn pix_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { pix: true, ..A });
}

#[test]
fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let legacy_blobs = [
        ("blobs", b"legacy default blob".as_slice()),
        ("blobs-pix", b"legacy PIX blob".as_slice()),
    ];
    for (folder, blob) in legacy_blobs {
        write_loose(&scratch.0.join(folder), PSO, blob, false);
    }

    let memory = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(memory.entries.is_none());
    assert!(!driver.request(&memory, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(driver.request(&memory, BLOB_A, true));
    assert!(!driver.request(&memory, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(memory);

    let next_process = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(!next_process.on_disk(PSO));
    assert_eq!(
        fs::read_dir(&scratch.0).unwrap().count(),
        legacy_blobs.len()
    );
    assert!(!driver.request(&next_process, BLOB_B, false));
    driver.assert_calls(&[Call::Compiled]);

    for pix in [false, true] {
        let store = disk(&scratch.0, WindowsIdentity { pix, ..A });
        assert!(!driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, BLOB_A);
    }
    for (folder, blob) in legacy_blobs {
        assert_eq!(
            fs::read(path_of(&scratch.0.join(folder), PSO)).unwrap(),
            [header(blob).as_slice(), blob].concat()
        );
    }
}

#[test]
fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let identity_b = WindowsIdentity { driver: 20, ..A };
    for (identity, blob) in [(A, BLOB_A), (identity_b, BLOB_B)] {
        let store = disk(&scratch.0, identity);
        driver.request(&store, blob, false);
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, blob);
    }

    let a = disk(&scratch.0, A);
    let data_path = a.entries.as_deref().unwrap().join(pack::DATA_FILE);
    let mut broken = fs::read(&data_path).unwrap();
    // Flip a payload byte after the 16-byte pack header + 32-byte VICBLOB header.
    broken[16 + HEADER] ^= 1;
    fs::write(&data_path, broken).unwrap();
    assert!(
        a.on_disk(PSO),
        "prewarm index still sees an entry until read validates its checksum"
    );
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Compiled]); // The failed checksum stopped the driver call.
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    let incompatible = b"intact blob the test driver will reject";
    let mut bufs = pack::WriteBuffers::new();
    a.pack
        .as_ref()
        .unwrap()
        .append_batch(
            &[pack::PendingWrite { name: PSO, blob: incompatible, pre_encoded: None, replace: true }],
            &mut bufs,
        )
        .unwrap();
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    driver.request(&a, BLOB_A, false);
    driver.request(&b, BLOB_B, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_B)]);
}

#[test]
fn wine_preserves_existing_blob_paths_and_reads() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let build = "0123456789abcdef";
    for (pix, vkd3d, folder) in [
        (false, None, "blobs"),
        (false, Some(build), "blobs-0123456789abcdef"),
        (true, Some(build), "blobs-pix"),
    ] {
        let legacy = scratch.0.join(folder);
        write_loose(&legacy, PSO, BLOB_A, false);
        let store = Store::new(&scratch.0, Scope::Wine { pix, vkd3d }, CAP);
        assert_eq!(store.entries.as_deref(), Some(legacy.as_path()));
        assert!(driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[]);
        driver.request(&store, BLOB_A, false);
        driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    }
}

fn retained_names(retained: &Retained) -> Vec<&str> {
    retained.order.iter().map(|(name, _)| name.as_str()).collect()
}

/// The ledger matches the map: the same names, and bytes the sum of both.
fn assert_ledger(map: &FxHashMap<String, Arc<[u8]>>, retained: &Retained) {
    let mut names = retained_names(retained);
    names.sort_unstable();
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(names, keys);
    let ledger: u64 = retained.order.iter().map(|(_, len)| *len as u64).sum();
    let held: u64 = map.values().map(|blob| blob.len() as u64).sum();
    assert_eq!(retained.bytes, ledger);
    assert_eq!(retained.bytes, held);
}

fn blob(len: usize) -> Arc<[u8]> {
    vec![0xAB; len].into()
}

#[test]
fn retained_blobs_evict_oldest_first_within_the_cap() {
    let (mut map, mut retained) = (FxHashMap::default(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "b"]);
    assert_eq!(retained.bytes, 8);
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["b", "c"]);
    assert!(!map.contains_key("a"));
    assert_ledger(&map, &retained);
    // Exactly at the cap stays.
    retain(&mut map, &mut retained, "d", blob(2), 10);
    assert_eq!(retained_names(&retained), ["b", "c", "d"]);
    assert_eq!(retained.bytes, 10);
    // One that needs two evicted.
    retain(&mut map, &mut retained, "e", blob(7), 10);
    assert_eq!(retained_names(&retained), ["d", "e"]);
    assert_eq!(retained.bytes, 9);
    assert_ledger(&map, &retained);
}

#[test]
fn a_retained_blob_replaced_is_counted_once_and_as_the_newest() {
    let (mut map, mut retained) = (FxHashMap::default(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    let replacement = blob(3);
    retain(&mut map, &mut retained, "a", replacement.clone(), 10);
    assert_eq!(retained_names(&retained), ["b", "a"]);
    assert_eq!(retained.bytes, 7);
    assert!(Arc::ptr_eq(&map["a"], &replacement));
    assert_ledger(&map, &retained);
    // The oldest is now "b", not the replaced "a".
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_ledger(&map, &retained);
    // The same name again and again never drifts.
    for len in [1, 5, 2, 6] {
        retain(&mut map, &mut retained, "c", blob(len), 10);
        assert_ledger(&map, &retained);
    }
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_eq!(retained.bytes, 9);
}

#[test]
fn a_blob_over_the_cap_is_not_retained_and_drops_the_one_it_replaces() {
    let (mut map, mut retained) = (FxHashMap::default(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "big", blob(11), 10);
    assert_eq!(retained_names(&retained), ["a"]);
    assert!(!map.contains_key("big"));
    // A refused blob's replacement too large: the refused one goes as well.
    retain(&mut map, &mut retained, "a", blob(11), 10);
    assert!(map.is_empty());
    assert_eq!(retained.bytes, 0);
    assert_ledger(&map, &retained);
}

#[test]
fn a_cap_of_zero_retains_nothing() {
    let (mut map, mut retained) = (FxHashMap::default(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 0);
    retain(&mut map, &mut retained, "empty", blob(0), 0);
    assert!(map.is_empty());
    assert!(retained.order.is_empty());
    assert_eq!(retained.bytes, 0);
}

/// The cap a store is given is the one it keeps to, whatever the
/// environment says (`retained_cap_now` is read only for the run's store):
/// with 0, a store without a folder reuses nothing, and with room, the same
/// store reuses its blob.
#[test]
fn a_process_store_keeps_to_the_cap_it_is_given() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let none = Store::new(&scratch.0, Scope::NativeWindows(None), 0);
    assert!(none.entries.is_none());
    for _ in 0..2 {
        assert!(!driver.request(&none, BLOB_A, true), "nothing retained to pass over for");
        driver.assert_calls(&[Call::Compiled]);
        assert!(!none.on_disk(PSO));
    }
    assert!(none.pending.lock().is_empty());

    let room = Store::new(&scratch.0, Scope::NativeWindows(None), BLOB_A.len() as u64);
    assert!(!driver.request(&room, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(room.on_disk(PSO));
    assert!(driver.request(&room, BLOB_A, true), "retained: passed over");
    assert!(!driver.request(&room, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn retained_cap_reads_megabytes_with_a_default() {
    assert_eq!(retained_cap(None), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some("not a number")), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some(" 16 ")), 16 << 20);
    assert_eq!(retained_cap(Some("0")), 0);
    assert_eq!(retained_cap(Some(&u64::MAX.to_string())), u64::MAX);
}

#[test]
fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
    assert!(blobs_switch(None));
    assert!(blobs_switch(Some("1")));
    assert!(blobs_switch(Some("")));
    assert!(!blobs_switch(Some("0")));
    assert!(!blobs_switch(Some(" 0 ")));
    assert!(!blobs_switch(Some("OFF")));
}

/// The only user of [`in_play`] among the tests, so no other test writes
/// these counters.
#[test]
fn in_play_splits_creations_from_their_blob_and_compiled() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let driver = Driver::default();
    let (before_from_blob, before_compiled) = in_play_counts();

    // No entry yet: compiled without one, its blob kept for the next.
    in_play(|| driver.request(&store, BLOB_A, false));
    // The kept blob: created from it.
    in_play(|| driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);

    let (from_blob, compiled) = in_play_counts();
    assert_eq!(compiled.n, before_compiled.n + 1);
    assert_eq!(from_blob.n, before_from_blob.n + 1);
    assert!(compiled.total_ms >= before_compiled.total_ms);
    assert!(from_blob.total_ms >= before_from_blob.total_ms);

    // Outside `in_play` a creation is not counted.
    driver.request(&store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert_eq!(in_play_counts(), (from_blob, compiled));
}

/// What a compile leaves for later runs is done after the pipeline is
/// published, in order and once; at once where nothing publishes it.
#[test]
fn a_blob_is_kept_only_once_its_pipeline_is_published() {
    let done = std::rc::Rc::new(RefCell::new(Vec::new()));
    let note = |what: &'static str| {
        let done = done.clone();
        move || done.borrow_mut().push(what)
    };
    once_published(note("nobody publishes"));
    assert_eq!(done.take(), ["nobody publishes"]);

    let unkept = Unkept::begin();
    once_published(note("first"));
    once_published(note("second"));
    note("published")();
    drop(unkept);
    assert_eq!(done.take(), ["published", "first", "second"]);

    // One that may be released has its blob kept before that.
    let unkept = Unkept::begin();
    once_published(note("blob"));
    unkept.keep();
    note("released")();
    once_published(note("made again"));
    drop(unkept);
    assert_eq!(done.take(), ["blob", "released", "made again"]);

    once_published(note("at once again"));
    assert_eq!(done.take(), ["at once again"]);
}

#[test]
fn a_making_that_unwinds_keeps_what_it_had_compiled() {
    let done = std::rc::Rc::new(RefCell::new(0));
    let kept = done.clone();
    let making = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _unkept = Unkept::begin();
        once_published(move || *kept.borrow_mut() += 1);
        std::panic::resume_unwind(Box::new(()));
    }));
    assert!(making.is_err());
    assert_eq!(*done.borrow(), 1);
    assert!(UNKEPT.with_borrow(Option::is_none), "nothing is put off any more");
}

/// The same through a store: absent while a draw could have the pipeline
/// already, there right after.
#[test]
fn a_store_has_a_put_off_blob_after_the_pipeline_is_published() {
    let scratch = Scratch::new();
    let store: &'static Store = Box::leak(Box::new(disk(&scratch.0, A)));
    let unkept = Unkept::begin();
    let made = pipeline_with(Some(store), PSO, "graphics", |_| Ok(BLOB_A), |store, blob: &&[u8], replace| {
        let blob: Arc<[u8]> = Arc::from(*blob);
        once_published(move || keep(store, PSO, blob, replace));
    });
    assert_eq!(made.unwrap(), BLOB_A);
    assert!(!store.on_disk(PSO), "returned before its blob is kept");
    drop(unkept);
    assert!(store.on_disk(PSO));
    await_persistence(store, BLOB_A);
}

#[test]
fn a_pipelines_code_is_known_from_its_name() {
    name("graphics", b"root", &[&[0; 300], &[0; 200]], "state");
    assert_eq!(CODE_BYTES.get(), 500);
    name("compute", b"root", &[&[0; 40]], "");
    assert_eq!(CODE_BYTES.get(), 40);
}

fn synthetic_pipeline_blob(len: usize) -> Vec<u8> {
    // Mimics compiled shader/PSO binary structure: structured tables, zero
    // padding, repeated instruction patterns, and moderate-entropy constants.
    let mut out = Vec::with_capacity(len);
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    for i in 0..len {
        let b = match i & 0x3f {
            0..=15 => 0,
            16..=31 => ((i >> 6) & 0xff) as u8,
            32..=47 => [0x44, 0x58, 0x42, 0x43, 0x01, 0x00, 0x00, 0x00][i & 7],
            _ => {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            }
        };
        out.push(b);
    }
    out
}

#[test]
fn vicblob2_lz4_roundtrip_compresses_and_reduces_size() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let large = synthetic_pipeline_blob(64 * 1024);

    let writer = disk(&scratch.0, A);
    assert!(!driver.request(&writer, &large, false));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&writer, &large);

    let data_bytes = fs::read(writer.entries.as_deref().unwrap().join(pack::DATA_FILE)).unwrap();
    assert_eq!(&data_bytes[16..16 + 8], TAG_V2);
    assert!(
        data_bytes.len() < large.len() / 2,
        "expected packed VICBLOB2 LZ4 to compress 64 KiB synthetic blob well, got {} bytes",
        data_bytes.len()
    );
    assert!(
        !entry(&writer).exists(),
        "packed container must not create loose per-PSO files"
    );
    drop(writer);

    // Reopen fresh store with empty pending map and verify bit-exact reload.
    let reader = disk(&scratch.0, A);
    assert!(reader.on_disk(PSO));
    assert!(!driver.request(&reader, &large, false));
    driver.assert_calls(&[Call::Accepted(&large)]);
}

#[test]
fn vicblob1_legacy_large_blobs_remain_readable_after_vicblob2() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let large = synthetic_pipeline_blob(64 * 1024);

    let probe = disk(&scratch.0, A);
    let path = entry(&probe);
    drop(probe);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let legacy = [header(&large).as_slice(), large.as_slice()].concat();
    assert_eq!(&legacy[..8], TAG);
    fs::write(&path, &legacy).unwrap();

    // Opening a store over a directory with legacy loose files serves them transparently.
    let store = disk(&scratch.0, A);
    assert!(store.on_disk(PSO));
    assert!(!driver.request(&store, &large, false));
    driver.assert_calls(&[Call::Accepted(&large)]);

    // Replacing a refused legacy blob writes to the packed container and shadows the loose file.
    let replacement = synthetic_pipeline_blob(32 * 1024);
    assert!(!driver.request(&store, &replacement, false));
    driver.assert_calls(&[Call::Rejected(&large), Call::Compiled]);
    await_persistence(&store, &replacement);
    drop(store);

    let reopened = disk(&scratch.0, A);
    assert!(!driver.request(&reopened, &replacement, false));
    driver.assert_calls(&[Call::Accepted(&replacement)]);
}

#[test]
fn vicblob2_corrupt_length_checksum_or_payload_is_damaged() {
    let large = synthetic_pipeline_blob(16 * 1024);
    let (hdr, payload) = encode(&large);
    assert_eq!(&hdr[..8], TAG_V2);
    let intact = [hdr.as_slice(), payload.as_ref()].concat();

    // Corrupt uncompressed length (even huge bogus length must be rejected before allocation).
    let mut bad_len = intact.clone();
    bad_len[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(decode(&bad_len), Found::Damaged));

    let mut bad_len_small = intact.clone();
    bad_len_small[8] ^= 1;
    assert!(matches!(decode(&bad_len_small), Found::Damaged));

    // Corrupt checksum byte.
    let mut bad_hash = intact.clone();
    bad_hash[16] ^= 0x80;
    assert!(matches!(decode(&bad_hash), Found::Damaged));

    // Corrupt compressed payload byte.
    let mut bad_payload = intact.clone();
    bad_payload[HEADER] ^= 1;
    assert!(matches!(decode(&bad_payload), Found::Damaged));

    // Truncated payload.
    assert!(matches!(decode(&intact[..HEADER]), Found::Damaged));
}

#[test]
fn incompressible_blob_falls_back_to_vicblob1() {
    // High-entropy xorshift stream that LZ4 cannot shrink.
    let mut x = 0x1234_5678_9abc_def0_u64;
    let random: Vec<u8> = (0..4096)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    let (hdr, payload) = encode(&random);
    assert_eq!(&hdr[..8], TAG, "incompressible blob should stay raw VICBLOB1");
    assert_eq!(payload.as_ref(), random.as_slice());

    let encoded = [hdr.as_slice(), payload.as_ref()].concat();
    match decode(&encoded) {
        Found::Blob(decoded) => assert_eq!(decoded.as_ref(), random.as_slice()),
        _ => panic!("expected intact VICBLOB1 decode"),
    }
}

#[test]
#[ignore = "benchmark"]
fn benchmark_vicblob2_lz4_vs_raw() {
    let blob = synthetic_pipeline_blob(256 * 1024);
    let raw_file = [header(&blob).as_slice(), blob.as_slice()].concat();
    let (hdr2, payload2) = encode(&blob);
    let lz4_file = [hdr2.as_slice(), payload2.as_ref()].concat();
    let iters = 1000usize;

    let t0 = Instant::now();
    for _ in 0..iters {
        let Found::Blob(b) = decode(&raw_file) else { panic!() };
        std::hint::black_box(b);
    }
    let raw_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    for _ in 0..iters {
        let Found::Blob(b) = decode(&lz4_file) else { panic!() };
        std::hint::black_box(b);
    }
    let lz4_ms = t1.elapsed().as_secs_f64() * 1e3;

    let t2 = Instant::now();
    for _ in 0..iters {
        let enc = encode(&blob);
        std::hint::black_box(enc);
    }
    let enc_ms = t2.elapsed().as_secs_f64() * 1e3;

    let total_gb = (blob.len() * iters) as f64 / 1e9;
    eprintln!(
        "VICBLOB2 benchmark (256 KiB x {iters}): raw={} B, lz4={} B ({:.1}% of raw) | \
         decode raw={raw_ms:.1} ms ({:.2} GB/s), lz4={lz4_ms:.1} ms ({:.2} GB/s) | \
         encode lz4={enc_ms:.1} ms ({:.2} GB/s)",
        raw_file.len(),
        lz4_file.len(),
        100.0 * lz4_file.len() as f64 / raw_file.len() as f64,
        total_gb / (raw_ms / 1e3),
        total_gb / (lz4_ms / 1e3),
        total_gb / (enc_ms / 1e3),
    );
}

#[test]
fn packed_container_recovers_from_torn_index_and_unindexed_data_tails() {
    use std::io::Write;
    let scratch = Scratch::new();
    let dir = scratch.0.join("pack-torn");
    let pack = pack::Pack::open(dir.clone());
    let mut bufs = pack::WriteBuffers::new();
    let b1 = synthetic_pipeline_blob(4096);
    let b2 = synthetic_pipeline_blob(8192);
    let k1 = "11111111111111111111111111111111";
    let k2 = "22222222222222222222222222222222";
    let k3 = "33333333333333333333333333333333";

    pack.append_batch(
        &[
            pack::PendingWrite { name: k1, blob: &b1, pre_encoded: None, replace: false },
            pack::PendingWrite { name: k2, blob: &b2, pre_encoded: None, replace: false },
        ],
        &mut bufs,
    )
    .unwrap();
    drop(pack);

    // Append torn junk to both pack.data and pack.index (simulating crash mid-write).
    let data_path = dir.join(pack::DATA_FILE);
    let index_path = dir.join(pack::INDEX_FILE);
    let valid_data_len = fs::metadata(&data_path).unwrap().len();
    let valid_index_len = fs::metadata(&index_path).unwrap().len();
    fs::OpenOptions::new().append(true).open(&data_path).unwrap().write_all(&[0xDE; 137]).unwrap();
    fs::OpenOptions::new().append(true).open(&index_path).unwrap().write_all(&[0xAD; 19]).unwrap();

    // Reopen read-only: both committed blobs survive, torn tail ignored.
    let reopened = pack::Pack::open(dir.clone());
    assert!(matches!(reopened.read(k1), Found::Blob(ref v) if v.as_ref() == b1.as_slice()));
    assert!(matches!(reopened.read(k2), Found::Blob(ref v) if v.as_ref() == b2.as_slice()));

    // Appending a third entry truncates torn tails cleanly and commits k3.
    let b3 = synthetic_pipeline_blob(2048);
    reopened
        .append_batch(&[pack::PendingWrite { name: k3, blob: &b3, pre_encoded: None, replace: false }], &mut bufs)
        .unwrap();
    drop(reopened);

    assert!(fs::metadata(&data_path).unwrap().len() > valid_data_len);
    assert_eq!(fs::metadata(&index_path).unwrap().len(), valid_index_len + 32);

    let final_pack = pack::Pack::open(dir);
    assert!(matches!(final_pack.read(k1), Found::Blob(ref v) if v.as_ref() == b1.as_slice()));
    assert!(matches!(final_pack.read(k2), Found::Blob(ref v) if v.as_ref() == b2.as_slice()));
    assert!(matches!(final_pack.read(k3), Found::Blob(ref v) if v.as_ref() == b3.as_slice()));
}

#[test]
fn packed_container_concurrent_readers_and_writer() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("pack-mt");
    let pack = Arc::new(pack::Pack::open(dir.clone()));
    let count = 128usize;
    let keys: Vec<String> = (0..count).map(|i| format!("{i:032x}")).collect();
    let blobs: Vec<Vec<u8>> = (0..count).map(|i| synthetic_pipeline_blob(2048 + (i * 67) % 8192)).collect();

    // Seed half before starting concurrent readers + writer.
    let mut bufs = pack::WriteBuffers::new();
    let first_half: Vec<_> = (0..count / 2)
        .map(|i| pack::PendingWrite { name: &keys[i], blob: &blobs[i], pre_encoded: None, replace: false })
        .collect();
    pack.append_batch(&first_half, &mut bufs).unwrap();

    std::thread::scope(|s| {
        for _ in 0..4 {
            let p = pack.clone();
            let keys = &keys;
            let blobs = &blobs;
            s.spawn(move || {
                for _ in 0..4 {
                    for i in 0..count / 2 {
                        match p.read(&keys[i]) {
                            Found::Blob(got) => assert_eq!(got.as_ref(), blobs[i].as_slice()),
                            _ => panic!("expected seeded key {i} to be readable concurrently"),
                        }
                    }
                }
            });
        }
        let p = pack.clone();
        let keys = &keys;
        let blobs = &blobs;
        s.spawn(move || {
            let mut bufs = pack::WriteBuffers::new();
            for chunk in (count / 2..count).collect::<Vec<_>>().chunks(8) {
                let batch: Vec<_> = chunk
                    .iter()
                    .map(|&i| pack::PendingWrite { name: &keys[i], blob: &blobs[i], pre_encoded: None, replace: false })
                    .collect();
                p.append_batch(&batch, &mut bufs).unwrap();
            }
        });
    });

    for i in 0..count {
        match pack.read(&keys[i]) {
            Found::Blob(got) => assert_eq!(got.as_ref(), blobs[i].as_slice()),
            _ => panic!("expected key {i} after concurrent write"),
        }
    }
}

#[test]
#[ignore = "benchmark"]
fn benchmark_packed_container_vs_loose_files() {
    let scratch = Scratch::new();
    let loose_dir = scratch.0.join("loose");
    let pack_dir = scratch.0.join("packed");
    let count = 2000usize;
    let keys: Vec<String> = (0..count)
        .map(|i| {
            let h = blake3::hash(&(i as u64).to_le_bytes());
            h.to_hex()[..32].to_owned()
        })
        .collect();
    let base_blob = synthetic_pipeline_blob(16 * 1024);

    // 1. Write benchmark (2,000 x 16 KiB blobs).
    let t0 = Instant::now();
    for key in &keys {
        write_loose(&loose_dir, key, &base_blob, false);
    }
    let loose_write_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let pack = pack::Pack::open(pack_dir.clone());
    let mut bufs = pack::WriteBuffers::new();
    for chunk in keys.chunks(64) {
        let batch: Vec<_> = chunk
            .iter()
            .map(|k| pack::PendingWrite { name: k, blob: &base_blob, pre_encoded: None, replace: false })
            .collect();
        pack.append_batch(&batch, &mut bufs).unwrap();
    }
    drop(pack);
    let packed_write_ms = t1.elapsed().as_secs_f64() * 1e3;

    // 2. Startup + on_disk() scan benchmark (2,000 hits + 2,000 misses).
    let miss_keys: Vec<String> = (count..count * 2)
        .map(|i| {
            let h = blake3::hash(&(i as u64).to_le_bytes());
            h.to_hex()[..32].to_owned()
        })
        .collect();

    let t2 = Instant::now();
    let mut loose_hits = 0usize;
    for key in keys.iter().chain(&miss_keys) {
        if fs::metadata(path_of(&loose_dir, key)).is_ok_and(|m| m.is_file() && m.len() > HEADER as u64) {
            loose_hits += 1;
        }
    }
    let loose_stat_ms = t2.elapsed().as_secs_f64() * 1e3;
    assert_eq!(loose_hits, count);

    let t3 = Instant::now();
    let reopened = Arc::new(pack::Pack::open(pack_dir.clone()));
    let mut packed_hits = 0usize;
    for key in keys.iter().chain(&miss_keys) {
        if reopened.on_disk(key) {
            packed_hits += 1;
        }
    }
    let packed_stat_ms = t3.elapsed().as_secs_f64() * 1e3;
    assert_eq!(packed_hits, count);

    // 3. 4-thread parallel warm read + decode benchmark (2,000 blobs).
    let t4 = Instant::now();
    std::thread::scope(|s| {
        for chunk in keys.chunks(count / 4) {
            let loose_dir = &loose_dir;
            s.spawn(move || {
                for key in chunk {
                    let bytes = fs::read(path_of(loose_dir, key)).unwrap();
                    let Found::Blob(b) = decode(&bytes) else { panic!() };
                    std::hint::black_box(b);
                }
            });
        }
    });
    let loose_read_ms = t4.elapsed().as_secs_f64() * 1e3;

    let t5 = Instant::now();
    std::thread::scope(|s| {
        for chunk in keys.chunks(count / 4) {
            let reopened = reopened.clone();
            s.spawn(move || {
                for key in chunk {
                    let Found::Blob(b) = reopened.read(key) else { panic!() };
                    std::hint::black_box(b);
                }
            });
        }
    });
    let packed_read_ms = t5.elapsed().as_secs_f64() * 1e3;

    eprintln!(
        "Packed vs Loose PSO Cache ({count} x 16 KiB blobs):\n  \
         Write  : loose={loose_write_ms:.1} ms | packed={packed_write_ms:.1} ms ({:.2}x)\n  \
         on_disk: loose={loose_stat_ms:.1} ms | packed(open+4k)={packed_stat_ms:.1} ms ({:.2}x)\n  \
         Read 4T: loose={loose_read_ms:.1} ms | packed={packed_read_ms:.1} ms ({:.2}x)",
        loose_write_ms / packed_write_ms,
        loose_stat_ms / packed_stat_ms,
        loose_read_ms / packed_read_ms,
    );
}
