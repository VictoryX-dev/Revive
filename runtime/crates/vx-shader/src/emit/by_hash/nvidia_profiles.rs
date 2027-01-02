// The entries of `by_hash::NVIDIA_PROFILES`: what `PROFILES` has for other cards, or nothing,
// and these programs run faster with on NVIDIA's 32-lane waves. They take the place of
// `PROFILES` there and are not looked at on any other card. This file is not in
// `crate::sources()`: each program's cache key takes what applies to it
// (`crate::emit::rules_for`). Like every profile they only choose where values are computed.
//
// Ported from Tequila 1.1.0 (`by_hash/profiles.rs`, `by_hash.rs`; GPL-3.0-or-later). Its
// entries chosen by instruction counts are left out: they were counted together with
// optimizer passes this translator does not have.
&[
    // Card times of an RTX 4080 in the open world (tequila-perf 8bac973).
    (0x922e1d0ee1e19a85, OptProfile::BalancedRemat),     // -0.012 ms against NoHoist
    (0x776d835da5ffa646, OptProfile::NoHoist),           // 0.612 -> 0.574 ms
    (0xdf11dcd012cd7382, OptProfile::AggressiveRemat),   // 0.575 -> 0.559 ms
    (0x0a5ecfee6b79e13b, OptProfile::AggressiveRemat),   // 0.186 -> 0.165 ms
    (0x48e74d16cbfa45e3, OptProfile::BalancedRemat),     // -0.010 ms against BalancedRematWide
    (0x6539386abadf88c7, OptProfile::Standard),          // 0.350 -> 0.321 ms
    (0xd141233c6ef29641, OptProfile::AggressiveRemat),   // 0.249 -> 0.237 ms
    (0x144249440a4b420e, OptProfile::Balanced),          // 0.130 -> 0.119 ms
    (0x398971d1222d8f95, OptProfile::Balanced),          // 0.235 -> 0.159 ms
    (0x8cb27ccf2d50c606, OptProfile::NoHoist),           // 0.263 -> 0.254 ms
    (0x488b12f581b37bfc, OptProfile::NoHoist),           // 0.190 -> 0.173 ms

    // larp-more-better's: nothing hoisted or sunk.
    (0x5e197ce95da2d6ad, OptProfile::NoHoist),
    (0x6697dff15287e544, OptProfile::NoHoist),

    // Foliage, terrain and glass: loads kept in their block or reused across blocks, whichever
    // keeps fewer values alive.
    (0x89a622617919c92a, OptProfile::BalancedRemat),
    (0xdf4b2c7798c14c90, OptProfile::RematOnly),
    (0x56a84ca73fca9a9c, OptProfile::NoFixedRemat),
    (0x5630e9f88a7bf24d, OptProfile::BalancedSinkRemat),
    // Traced glass and reflections' resolve: fewer reads in the inner loop.
    (0xbb85ae39b74872a7, OptProfile::RematOnly),
    (0x4be59685cba35bdf, OptProfile::RematOnly),
    (0xa6478bc7f3711c07, OptProfile::RematOnly),
    (0x7168dd781ca7efb9, OptProfile::RematOnly),
]
