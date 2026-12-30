//! Linked mesh and pixel stages share the packed translator cache. Native
//! variants and the bytes passed to the PSO cache stay unchanged.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, OnceLock};

use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use vx_shader::emit::HostShader;
use vx_shader::{Container, FourCC, ShaderError};

use super::{Bindings, Shader};

use crate::shader_cache::{VARIANT_LINKED_MESH as MESH, VARIANT_LINKED_PIXEL as PIXEL};

type Key = [u8; 32];
type Linked = Result<Arc<HostShader>, String>;

impl Bindings {
    fn emit<R>(self, f: impl FnOnce(bool) -> R) -> R {
        match self {
            Self::Normal => f(false),
            Self::Lean => f(true),
            Self::Lists => vx_shader::emit::with_list_bindings(|| f(false)),
        }
    }
}

// For a mesh stage the mode bit selects a narrowed pixel signature.
// For a pixel stage it selects the quad mask variant.
fn key(variant: u8, hash: &Key, mode: bool, bindings: Bindings, inputs: Option<&[u8]>) -> Key {
    // The packed cache already scopes entries to the translator and host.
    // Invalidate linked entries independently when this code changes.
    static SOURCE: LazyLock<blake3::Hash> = LazyLock::new(|| blake3::hash(include_bytes!("links.rs")));
    let mut h = blake3::Hasher::new();
    h.update(b"vx-linked-v3");
    h.update(SOURCE.as_bytes());
    h.update(&[variant, u8::from(mode), bindings as u8, u8::from(inputs.is_some())]);
    h.update(hash);
    if let Some(data) = inputs {
        h.update(data);
    }
    *h.finalize().as_bytes()
}

pub(super) fn mesh(
    ms: &Shader,
    cached: &[u8],
    pixel: &[u8],
    bindings: Bindings,
    relink_pixel: bool,
) -> Result<Option<Arc<HostShader>>, String> {
    let Some(link) = vx_shader::emit::mesh_link(&ms.container, cached, pixel).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let digest = key(MESH, &ms.full_hash, relink_pixel, bindings, link.pixel_inputs());
    cached_link(ms, MESH, digest, || bindings.emit(|lean| link.emit(lean, relink_pixel))).map(Some)
}

pub(super) fn pixel(ps: &Shader, masked: bool, bindings: Bindings) -> Linked {
    let digest = key(PIXEL, &ps.full_hash, masked, bindings, None);
    cached_link(ps, PIXEL, digest, || {
        bindings.emit(|lean| vx_shader::emit::link_pixel(&ps.container, masked, lean))
    })
}

static CACHE: LazyLock<Links> = LazyLock::new(Links::default);
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

pub(super) fn counts() -> (u64, u64, u64) {
    (
        HITS.load(Relaxed),
        MISSES.load(Relaxed),
        CACHE.shared.load(Relaxed),
    )
}

fn cached_link(
    shader: &Shader,
    variant: u8,
    digest: Key,
    emit: impl FnOnce() -> Result<HostShader, ShaderError>,
) -> Linked {
    CACHE.get(digest, || {
        crate::descriptor::host::probe_view_limit();
        let mut translated = false;
        let result =
            crate::shader_cache::host_shader_with_meta(&shader.container, &digest, variant, || {
                translated = true;
                MISSES.fetch_add(1, Relaxed);
                let host = emit().map_err(|e| e.to_string())?;
                // Use the original program for CODE-rule validation, as for
                // native variants. No program decode or linking on a packed hit.
                let c = Container::parse(&shader.container).map_err(|e| e.to_string())?;
                let programs = match c.part(FourCC::DXIL) {
                    Some(part) => {
                        vx_shader::native_programs(part.data).map_err(|e| e.to_string())?
                    }
                    None => Vec::new(),
                };
                let mut meta = super::super::program_meta(programs);
                // Only the original translation owns the resource bindings.
                meta.used = Vec::new();
                Ok((host, meta))
            });
        if !translated && result.is_ok() {
            HITS.fetch_add(1, Relaxed);
        }
        result.map(|(host, _)| host)
    })
}

// Coalesce concurrent links and retain a short FIFO of recent outputs for
// PSO variants. The key owns only a digest, never the source containers.
// Translator settings are fixed for the lifetime of the host device.
const RECENT: usize = 32;
const MAX_DXIL: usize = 256 << 10;

#[derive(Default)]
struct Slots {
    by_key: FxHashMap<Key, Arc<OnceLock<Linked>>>,
    completed: VecDeque<Key>,
}

#[derive(Default)]
struct Links {
    slots: Mutex<Slots>,
    shared: AtomicU64,
}

impl Links {
    fn get(&self, key: Key, load: impl FnOnce() -> Result<HostShader, String>) -> Linked {
        let cell = {
            let mut slots = self.slots.lock();
            if slots.by_key.len() >= 2 * RECENT {
                // A worker can unwind out of translation. Keep every live
                // flight but shed abandoned, uninitialized slots.
                slots
                    .by_key
                    .retain(|_, slot| slot.get().is_some() || Arc::strong_count(slot) > 1);
            }
            slots.by_key.entry(key).or_default().clone()
        };
        let mut owner = false;
        let result = cell.get_or_init(|| {
            owner = true;
            load().map(Arc::new)
        });
        if owner {
            let mut slots = self.slots.lock();
            if result.as_ref().is_ok_and(|s| s.dxil.capacity() <= MAX_DXIL) {
                slots.completed.push_back(key);
                if slots.completed.len() > RECENT {
                    let old = slots.completed.pop_front().unwrap();
                    slots.by_key.remove(&old);
                }
            } else {
                // A failed attempt can be retried by a later PSO.
                slots.by_key.remove(&key);
            }
        } else if result.is_ok() {
            self.shared.fetch_add(1, Relaxed);
        }
        result.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vx_shader::emit::host::stub_ps;

    // Run in a separate test process. Compare the packed path and a second
    // request with the uncached translator, on privately held local inputs.
    #[test]
    #[ignore = "offline replay with a private catalog and mesh:pixel pairs"]
    fn replay_linked_pairs_offline() {
        use std::{env, path::PathBuf, time::Instant};
        use vx_shader::emit::{link_mesh, link_pixel, translate};
        // No real device, even when the cache build digest probes the view limits.
        assert!(crate::host::host_cell().set(None).is_ok());
        let _ = crate::shader_cache::build();
        let dir = PathBuf::from(env::var_os("REVIVE_LIST_BENCH_DIR").unwrap());
        if let Some(dir) = env::var_os("REVIVE_LINK_BENCH_CACHE") {
            crate::shader_cache::use_shader_cache(dir.into());
        }
        let pairs: Vec<_> = env::var("REVIVE_LINK_BENCH_PAIRS").unwrap()
            .split_whitespace()
            .map(|pair| {
                let (m, p) = pair.split_once(':').unwrap();
                (u64::from_str_radix(m, 16).unwrap(), u64::from_str_radix(p, 16).unwrap())
            })
            .collect();
        assert!(!pairs.is_empty());
        let wanted = pairs.iter().flat_map(|&(m, p)| [m, p]).collect();
        let path = dir.join("created-shaders.bin");
        let mut resolve = crate::pipeline::created::replay_shaders(&path, &wanted);
        for (m, p) in pairs {
            let pair = format!("{m:016x}:{p:016x}");
            let ms = resolve("mesh", m).unwrap();
            let ps = resolve("pixel", p).unwrap();
            let a = translate(&ms.container).unwrap();
            let b = translate(&ps.container).unwrap();
            let start = Instant::now();
            let Some(expected_m) = link_mesh(&ms.container, &a.dxil, &b.dxil, false).unwrap() else {
                // A full mesh signature goes straight to the normal packed
                // translations. Verify both stages and the no-link decision.
                for run in 1..=2 {
                    let start = Instant::now();
                    let actual_m = crate::pipeline::translate(&ms.container, &ms.full_hash, false, false, false).unwrap();
                    let actual_p = crate::pipeline::translate(&ps.container, &ps.full_hash, false, false, false).unwrap();
                    let elapsed = start.elapsed();
                    assert!(actual_m.host == a && actual_p.host == b);
                    assert!(mesh(&ms, &actual_m.host.dxil, &actual_p.host.dxil, Bindings::Normal, true).unwrap().is_none());
                    eprintln!("pair={pair} run={run} normal={elapsed:?} link=unnecessary");
                }
                continue;
            };
            let expected_p = link_pixel(&ps.container, false, false).unwrap();
            let baseline = start.elapsed();
            for run in 1..=2 {
                let start = Instant::now();
                let actual_m = mesh(&ms, &a.dxil, &b.dxil, Bindings::Normal, true).unwrap().unwrap();
                let actual_p = pixel(&ps, false, Bindings::Normal).unwrap();
                let elapsed = start.elapsed();
                assert!(*actual_m == expected_m && *actual_p == expected_p);
                assert!(super::super::same_binding_abi(&actual_m, &a));
                assert!(super::super::same_binding_abi(&actual_p, &b));
                eprintln!("pair={pair} run={run} uncached={baseline:?} cached={elapsed:?}");
            }
        }
        crate::shader_cache::flush();
        eprintln!("linked counts (disk, translated, shared) {:?}", counts());
    }

    #[test]
    fn unchanged_mesh_bypasses_the_link_cache_and_pixel_parse() {
        let bytes = stub_ps().dxil;
        let ms = Shader {
            stage: "mesh",
            hash: String::new(),
            full_hash: *blake3::hash(&bytes).as_bytes(),
            cull: false,
            container: Arc::from(bytes.as_slice()),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            lists: OnceLock::new(),
            overwrite: OnceLock::new(),
        };
        let invalid = b"not a DXBC";
        assert!(mesh(&ms, &bytes, invalid, Bindings::Normal, true).unwrap().is_none());
        assert!(mesh(&ms, invalid, &bytes, Bindings::Normal, true).is_err());
    }

    #[test]
    fn mesh_link_ignores_pixel_body_but_keeps_exact_signature() {
        let original = stub_ps().dxil;
        let c = Container::parse(&original).unwrap();
        let outputs = c.part(FourCC::OSG1).unwrap().offset;
        let body = c.part(FourCC::DXIL).unwrap().offset;
        let mut reduced = original.clone();
        reduced[outputs + 8..outputs + 12].fill(0);
        let mut pixel = original.clone();
        // Treat the stub's nonempty output as its first input. This test
        // only parses the container and compares keys, never executes it.
        if let Some(inputs) = c.part(FourCC::ISG1) {
            pixel[inputs.offset..inputs.offset + 4].copy_from_slice(b"SKIP");
        }
        pixel[outputs..outputs + 4].copy_from_slice(b"ISG1");
        let digest = |bytes: &[u8]| {
            let link = vx_shader::emit::mesh_link(&original, &reduced, bytes).unwrap().unwrap();
            key(MESH, &[1; 32], false, Bindings::Normal, link.pixel_inputs())
        };
        let first = digest(&pixel);
        pixel[body + 8] ^= 1;
        assert_eq!(first, digest(&pixel));
        pixel[outputs + 8 + 8 + 25] ^= 1;
        assert_ne!(first, digest(&pixel));
    }

    #[test]
    fn link_keys_separate_stages_code_signatures_and_modes() {
        use Bindings::*;
        assert_eq!(Bindings::for_stage(true, true, false), Normal);
        assert_eq!(Bindings::for_stage(false, true, false), Lists);
        assert_eq!(Bindings::for_stage(true, true, true), Lean);
        assert_eq!(Bindings::for_stage(false, true, true), Lists);
        let source = [42; 32];
        let keys = [
            key(MESH, &source, false, Normal, None),
            key(MESH, &source, false, Normal, Some(b"")),
            key(MESH, &source, false, Normal, Some(b"abcd")),
            key(MESH, &source, true, Normal, Some(b"abcd")),
            key(MESH, &source, false, Normal, Some(b"abce")),
            key(MESH, &source, false, Lean, Some(b"abcd")),
            key(MESH, &source, false, Lists, Some(b"abcd")),
            key(MESH, &[40; 32], false, Normal, Some(b"abcd")),
            key(PIXEL, &source, false, Normal, None),
            key(PIXEL, &source, true, Normal, None),
            key(PIXEL, &source, false, Lean, None),
            key(PIXEL, &source, false, Lists, None),
            key(PIXEL, &[41; 32], false, Normal, None),
        ];
        let links = Links::default();
        for (i, k) in keys.into_iter().enumerate() {
            let first = links.get(k, || Ok(stub_ps())).unwrap();
            assert_eq!(links.shared.load(Relaxed), i as u64);
            let hit = links.get(k, || panic!("duplicate translation")).unwrap();
            assert!(Arc::ptr_eq(&first, &hit));
        }
    }

    #[test]
    fn concurrent_links_share_one_translation() {
        let links = Links::default();
        let start = std::sync::Barrier::new(8);
        let calls = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    let host = links.get([1; 32], || {
                        calls.fetch_add(1, Relaxed);
                        Ok(stub_ps())
                    });
                    assert!(!host.unwrap().dxil.is_empty());
                });
            }
        });
        assert_eq!(calls.load(Relaxed), 1);
        assert_eq!(links.shared.load(Relaxed), 7);
    }

    #[test]
    fn failed_links_retry_and_recent_storage_is_bounded() {
        let links = Links::default();
        // Simulate abandoned cells from a panicking translator and a
        // concurrent live flight. Its owner still holds a strong reference.
        let active = Arc::new(OnceLock::new());
        {
            let mut slots = links.slots.lock();
            for i in 0..2 * RECENT {
                slots.by_key.entry([i as u8; 32]).or_default();
            }
            slots.by_key.insert([254; 32], active.clone());
        }
        let k = [0; 32];
        assert_eq!(
            links.get(k, || Err("unsupported".into())).unwrap_err(),
            "unsupported"
        );
        {
            let mut slots = links.slots.lock();
            assert_eq!(slots.by_key.len(), 1);
            assert!(Arc::ptr_eq(
                &slots.by_key.remove(&[254; 32]).unwrap(),
                &active
            ));
        }
        let first = links.get(k, || Ok(stub_ps())).unwrap();
        for i in 1..=RECENT {
            links.get([i as u8; 32], || Ok(stub_ps())).unwrap();
        }
        assert_eq!(links.slots.lock().by_key.len(), RECENT);
        let next = links.get(k, || Ok(stub_ps())).unwrap();
        assert!(!Arc::ptr_eq(&first, &next));
        assert_eq!(first, next);
        let large = [255; 32];
        links
            .get(large, || {
                let mut s = stub_ps();
                s.dxil.resize(MAX_DXIL + 1, 0);
                Ok(s)
            })
            .unwrap();
        assert!(!links.slots.lock().by_key.contains_key(&large));
    }

    #[test]
    fn packed_link_reopens_without_emitting_and_leaves_native_entry_distinct() {
        use crate::shader_cache::{NativeMeta, PackedCache, VARIANT_NORMAL};
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vx-link-{}-{unique}", std::process::id()));
        let digest = key(PIXEL, &[7; 32], true, Bindings::Normal, None);
        let meta = NativeMeta {
            code_rules_digest: vx_shader::emit::code_rules_digest(10, 4),
            code_len: 10,
            code_fnv: 4,
            ..Default::default()
        };
        let linked = stub_ps();
        {
            let cache = PackedCache::open(dir.clone()).unwrap();
            cache
                .get_or_translate(PIXEL, &[1; 32], false, false, &[2; 32], &digest, || {
                    Ok((linked.clone(), meta.clone()))
                })
                .unwrap();
            cache.flush();
        }
        {
            let cache = PackedCache::open(dir.clone()).unwrap();
            let cold = || Err("unexpected miss".to_owned());
            let hit =
                cache.get_or_translate(PIXEL, &[1; 32], false, false, &[2; 32], &digest, cold);
            assert_eq!(hit.unwrap(), (linked, meta));
            for (variant, wave32, rules) in [
                (VARIANT_NORMAL, false, 2),
                (PIXEL, true, 2),
                (PIXEL, false, 3),
            ] {
                assert!(
                    cache
                        .get_or_translate(
                            variant,
                            &[1; 32],
                            wave32,
                            false,
                            &[rules; 32],
                            &digest,
                            cold
                        )
                        .is_err()
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
