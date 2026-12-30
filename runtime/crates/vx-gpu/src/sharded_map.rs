//! 64-way cache-line-padded (`#[repr(align(128))]`) sharded lookup tables with
//! `OneOrMany<T>` inline storage for hot texture/view tracking maps
//! (adapted from `Glypto/Sauce` `ffcf29b`, GPL-3.0-or-later).
//!
//! - 64 shards padded to 128 bytes eliminate false sharing across adjacent
//!   cache-line prefetchers when multiple recording threads query or update
//!   texture tables concurrently.
//! - `OneOrMany<T>` avoids heap `Vec` allocations for the common single-entry
//!   case per virtual address.
//! - Kill switch: `VICTORYX_SHARDED_TEX_TABLES=0` routes all keys to shard 0
//!   (single-lock A/B baseline).

use std::sync::OnceLock;

use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};

pub(crate) const SHARDS: usize = 64;

/// Inline single-item storage that spills to `Vec<T>` only when multiple items
/// share the same key (zero heap allocation in the common 1-item case).
#[derive(Debug)]
pub(crate) enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

impl<T> OneOrMany<T> {
    #[inline]
    pub(crate) fn push(&mut self, value: T) {
        match self {
            Self::One(_) => {
                let placeholder = Self::Many(Vec::new());
                let prev = std::mem::replace(self, placeholder);
                if let Self::One(first) = prev {
                    *self = Self::Many(vec![first, value]);
                }
            }
            Self::Many(list) => list.push(value),
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        match self {
            Self::One(item) => std::slice::from_ref(item),
            Self::Many(list) => list.as_slice(),
        }
    }

    /// Retains elements matching `keep`; returns `true` if now empty.
    #[inline]
    pub(crate) fn retain_is_empty(&mut self, mut keep: impl FnMut(&T) -> bool) -> bool {
        match self {
            Self::One(item) => !keep(item),
            Self::Many(list) => {
                list.retain(|v| keep(v));
                list.is_empty()
            }
        }
    }
}

fn enabled_value(v: Option<&str>) -> bool {
    !v.map(str::trim)
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether 64-way sharding is enabled for hot texture tracking tables
/// (`VICTORYX_SHARDED_TEX_TABLES`, default ON unless `0`/`off`/`false`/`no`).
#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled_value(std::env::var("VICTORYX_SHARDED_TEX_TABLES").ok().as_deref());
        tracing::info!(
            on,
            shards = if on { SHARDS } else { 1 },
            "hot texture tracking tables: 64-way align(128) sharding (VICTORYX_SHARDED_TEX_TABLES)"
        );
        on
    })
}

#[inline]
fn shard_index(address: u64, sharded: bool) -> usize {
    if !sharded {
        return 0;
    }
    ((address.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58) as usize & (SHARDS - 1)
}

#[repr(align(128))]
struct PaddedShard<T>(RwLock<T>);

/// 64-way `#[repr(align(128))]` sharded table keyed by `u64` address.
pub(crate) struct ShardedTable<T> {
    shards: OnceLock<Box<[PaddedShard<T>; SHARDS]>>,
}

impl<T: Default> ShardedTable<T> {
    pub(crate) const fn new() -> Self {
        Self { shards: OnceLock::new() }
    }

    #[inline]
    fn table(&self) -> &[PaddedShard<T>; SHARDS] {
        self.shards.get_or_init(|| {
            let v: Vec<PaddedShard<T>> = (0..SHARDS).map(|_| PaddedShard(RwLock::new(T::default()))).collect();
            v.into_boxed_slice().try_into().unwrap_or_else(|_| unreachable!("SHARDS length"))
        })
    }

    #[inline]
    pub(crate) fn read(&self, address: u64) -> RwLockReadGuard<'_, T> {
        let idx = shard_index(address, enabled());
        self.table()[idx].0.read()
    }

    #[inline]
    pub(crate) fn write(&self, address: u64) -> RwLockWriteGuard<'_, T> {
        let idx = shard_index(address, enabled());
        self.table()[idx].0.write()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustc_hash::FxHashMap;

    #[test]
    fn one_or_many_transitions_cleanly_between_inline_and_vec() {
        let mut slot = OneOrMany::One(10usize);
        assert_eq!(slot.as_slice(), &[10]);
        assert!(slot.retain_is_empty(|&x| x != 10));
        assert!(!slot.retain_is_empty(|&x| x == 10));

        slot.push(20);
        assert_eq!(slot.as_slice(), &[10, 20]);
        slot.push(30);
        assert_eq!(slot.as_slice(), &[10, 20, 30]);
        assert!(!slot.retain_is_empty(|&x| x != 20));
        assert_eq!(slot.as_slice(), &[10, 30]);
        assert!(slot.retain_is_empty(|_| false));
        assert!(slot.as_slice().is_empty());
    }

    #[test]
    fn enabled_switch_parses_defaults_and_kill_values() {
        assert!(enabled_value(None));
        assert!(enabled_value(Some("1")));
        assert!(enabled_value(Some("on")));
        assert!(!enabled_value(Some("0")));
        assert!(!enabled_value(Some("off")));
        assert!(!enabled_value(Some("false")));
        assert!(!enabled_value(Some("no")));
    }

    #[test]
    fn shard_index_spreads_addresses_and_collapses_when_disabled() {
        let mut seen = [false; SHARDS];
        for i in 0u64..1024 {
            let addr = 0x1_0000_0000 + i * 0x10000;
            assert_eq!(shard_index(addr, false), 0);
            seen[shard_index(addr, true)] = true;
        }
        assert!(seen.iter().all(|&s| s), "expected all {SHARDS} shards to be hit");
    }

    #[test]
    fn sharded_table_reads_and_writes_across_addresses() {
        let table: ShardedTable<FxHashMap<u64, usize>> = ShardedTable::new();
        for i in 0u64..256 {
            let addr = 0x2_0000_0000 + i * 0x1000;
            table.write(addr).insert(addr, i as usize);
        }
        for i in 0u64..256 {
            let addr = 0x2_0000_0000 + i * 0x1000;
            assert_eq!(table.read(addr).get(&addr).copied(), Some(i as usize));
        }
    }
}
