# Permissions

VictoryX contains three kinds of material that it does not publish under its
own licence alone. For each, this page records **what the maintainer states**
about the permission to use and publish it, and the scope as stated.

The documents themselves are held by the maintainer. The fields marked
**to be filled in by the maintainer** are deliberately empty: this page
records no wording, name or date that the maintainer has not supplied.

## 1. XCL

| | |
|---|---|
| Material | `runtime/crates/victory-loader/src/console_insn_decode.rs` (XCL's `insn.rs`, unchanged) and `runtime/crates/victory-loader/src/console_insn.rs` (ported from XCL's `eh.rs`): emulation of console-only CPU instructions, which makes VictoryX run on Intel CPUs |
| Origin | XCL, https://github.com/ivall/xcl |
| XCL's published licence | GPL-2.0-only. The files keep that notice. |
| Maintainer's statement | There is an existing collaborative agreement between VictoryX and XCL's developers: VictoryX may incorporate XCL's code, provided XCL's work is properly credited and VictoryX contributes towards strengthening the community both projects are part of. Opening VictoryX's source is in line with that. |
| Scope as stated | Incorporation of XCL's code in VictoryX, on the two conditions above (credit; contribution to the shared community). No relicensing of XCL's code under GPL-3.0-or-later, or any other formal licence grant, is stated. |
| Credit given | CREDITS.md (first among the upstream projects), THIRD_PARTY_NOTICES.md, NOTICE, the README's acknowledgements and both source files' headers, each with a link to https://github.com/ivall/xcl |
| Status | Clarification on licence compatibility requested by the maintainer from XCL; pending. (XCL's code is GPL-2.0-only; VictoryX is GPL-3.0-or-later.) |
| Grantor | *to be filled in by the maintainer* |
| Date | *to be filled in by the maintainer* |
| Wording of the agreement | *to be filled in by the maintainer* |
| Wording of the compatibility clarification | *to be filled in by the maintainer when it arrives* |

## 2. BCPack tables

| | |
|---|---|
| Material | `runtime/crates/victory-formats/src/bcpack-tables.bin` (77,982 bytes): the constant tables of the BCPack texture format (entropy models, index rank tables, BC7 control codes, per-format dictionaries), read by `runtime/crates/victory-formats/src/bcpack.rs` |
| Provenance as recorded in the repository | They arrived with the VIctory baseline that VictoryX's runtime was imported from (2026-11-27). `runtime/docs/asset-policy.md` says they are part of the format and not the project's work, that the repository's licence does not cover them, and that they shipped with VIctory by that project owner's decision of 2026-11-23. How the values were obtained is not recorded in the repository. |
| Maintainer's statement | The maintainer states permission to publish the tables. |
| Scope as stated | Publication of the table file with VictoryX. |
| Grantor | *to be filled in by the maintainer* |
| Date | *to be filled in by the maintainer* |
| Wording of the grant | *to be filled in by the maintainer* |

## 3. Title-specific compatibility material

| | |
|---|---|
| Material | Material in the code that is specific to one title: offsets in its executable, short runs of its code compared byte for byte before a place is patched, shader hashes and shader names, and the title's name and executable name in code and comments. The main files are `runtime/crates/victory-loader/src/{resolution.rs, frame_rate.rs, descriptor_sites.rs}`, `runtime/apps/victory/src/fsr_4k.rs`, `runtime/crates/victory-gpu/src/{port.rs, port_descriptors.rs, draw.rs, pipeline/make.rs}`, and comments in `victory-gpu`, `victory-hle` and `victory-shader`. |
| Maintainer's statement | The maintainer states that the necessary publication rights are held. |
| Scope as stated | The compatibility functionality as it is (offsets, compared code bytes, shader hashes and names, title names in code). Public prose (README, documentation, issues) stays title-neutral. No game files, assets, executables or firmware are part of VictoryX or its packages. |
| Grantor | *to be filled in by the maintainer* |
| Date | *to be filled in by the maintainer* |
| Wording of the grant | *to be filled in by the maintainer* |
