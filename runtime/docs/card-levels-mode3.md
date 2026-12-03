# `VICTORY_CARD_LEVELS=3`: levels the title showed it put in its memory

- **Branch:** `rc3/gpu-written-levels`, commit ae9c9ad on 64fb69a.
- **Status:** not built yet. The default stays `1`.
- **Why:** the shoreline analysis (`shoreline-owner-answers.md`, C2) found a texture the title grows on the card whose large levels are never uploaded and keep zeros up close. That is the dark water. Mode 2 would bring them up, but it also uploads what title memory holds under a bake target, which can be another texture's.

## The rule

A level the card did not write is uploaded from title memory only when a view showed the title put its bytes there:
- Each title texture keeps the first level its first view showed, and the lowest level any view has shown since (`resource::Hosted::shown`, kept by `resource::note_shown`).
- **Where views are noted:** only where the title writes a view of a texture it made, the device method `CreateShaderResourceView` (`descriptor::create_srv`, `note_title_view`).
  - **Not noted at the runtime's resolver** (`descriptor::host::placed_texture`): the mirror, flip and draw paths resolve views the runtime holds, at its own time. That resolver is 64fb69a's again.
  - **Not noted for `CopyDescriptors`:** a copy is an earlier write's levels, at a later time.
  - **Not noted for the runtime's own wants:** `texture::alias` and the upload-ahead queue.
  - **Not noted for views of memory the title placed itself** (device method 0x230). Those resolve to a texture the runtime makes per address and description (`resource::texture_at`). The title has no pointer to it, so none of its copies or resolves writes it, and the card never has a record for it. (f12c0dd noted them there, and its fixtures copied into such textures, which the title cannot do.)
  - **Nothing at all at `VICTORY_CARD_LEVELS=0`.**
- **The record begins again at every one of the title's card writes into the texture** (Copy, CopyTextureRegion, Resolve: `resource::restart_shown`), whatever it held. See "Reuse" below.
- A level from that lowest level up to (not including) the first view's level is *shown* (`texture::levels::widened`).
- Every other level the card did not write is left out, as at `1`.

| Mode | What the card wrote | Levels the card did not write |
|---|---|---|
| `1` | left out | left out |
| `2` | left out | uploaded |
| `3` | left out | uploaded only if shown, otherwise left out |

### Which evidence, and why

Of the three candidates the review named:

**A view of lower levels after the first view: chosen.**
- It is the title's own statement, made when it rewrites the view (the visible reload).
- The runtime already sees every view of a placed texture (`descriptor::host` `placed_texture` and `replace_title_srv` call `want_level`).
- It costs two relaxed loads per view once a texture's views stop widening, and a write only when a view lowers what is kept. There is no lock, and nothing at all at `0`. The figure is under "Cost".
- The runtime documents the pattern itself: "a title that streams a texture in writes its view again with more mips each time some arrive" (`descriptor/host.rs`, the keep-views branch).

**Writes, maps or commits of the level's pages after the card's copy: not used, for now.**
- This branch has no per-level write record for textures: the staging hash covers the whole upload.
- The commit notice is on rc3/texture-streaming, not here.
- A sampled print of each level at the card's first copy, compared at the upload, would work. It is the fallback if the owner's run shows the shoreline textures counted under "no view" (see Limits).

**Memory mapped whole and not all zeros: not used.**
- Another texture's bytes are mapped and not zeros too. That is exactly the bad case, so it is no evidence.

### The recorded bad cases stay out (`list.rs` `copy_texture_region`, about 1325-1340)

**The bake atlas** (a 2048x2048 BC3 texture the title copies baked decorations into, at most 256x256 a bake, drawn over a character's face with other textures' bytes where nothing was baked):
- The atlas is made, copied into, and drawn from level 0.
- Its first view shows every level, so no later view shows a lower level than the first. Nothing is shown, and every level the card did not write is left out.
- The parts of level 0 outside a bake are inside a subresource the card wrote, which is left out in every mode.

**The specks on a forehead** (run n04, `VICTORY_COPY_OVER_TITLE=title`: title memory uploaded under the first copy into a texture):
- That upload is the copy path's own, not this rule's. It is still governed by `VICTORY_COPY_OVER_TITLE` (default: zeros under a first copy into a texture no list used).
- For the levels the copy did not write, the texture's first view showed all of them and no view showed more, so nothing is shown and nothing is uploaded.

**Narrowing:** a view of *fewer* levels after the first (a view from level 1 after one from level 0) shows nothing new. The bake fixture makes both views.

### Where it is decided (ae9c9ad)

**When the upload is asked for** (`texture::upload_from`):
- At `3`, a texture the card wrote, of which no level is shown, is left out at once, as at `1`: no staging buffer.
- One with a shown level goes on, to be decided at the submission.

**At the submission** (`PreludeUpload::left_out`, `finish_refresh`):
- What is left out is the card's subresources plus those of levels not shown (`levels::leaving`). The level of a host subresource is the host copy's base plus its index modulo the copy's levels.
- If that is all of the upload, nothing is read from title memory and nothing is recorded (`levels::leaves_all`).
- Otherwise the rest is uploaded, the left-out subresources skipped as at `2` (`record`, the store prefill).

## C1: a card-written copy that lacks the levels a view shows

At 64fb69a, `want_level` keeps a host copy the card wrote at its level count, in every mode but `0`. Made from level b, it lacks levels below b, so a view from level 0 shows blur. Mode 3 does the same for now.

**What would be right:** a copy of more levels, holding the card's levels (from the old copy) and the shown levels (from title memory).

### Design: grow the copy on the card

1. **In `want_level`,** for a card-written copy whose shown levels reach below its base b, make the larger copy from the new base b' (as `host_copy` would, within `take_grow` if capped). Keep the old one on `REPLACED`.
2. **Copy the old copy's subresources into the new one, on the card.**
   - Old subresource `s` (level `b + s % m`, slice `s / m`, with m the old copy's levels) goes to new subresource `(b - b' + s % m) + (s / m) * m'`, with m' the new copy's levels.
   - This must be recorded before any later write into the new copy. So: inline, into the list whose recording made the new copy (`host_copy` is reached from `copy_texture_region` and from uploads while recording).
3. **Re-key the texture's `levels::WRITTEN` record by the same shift.** The indices are host indices.
4. **Upload the shown levels b'..b-1 from title memory, by mode 3's rule.**
5. **Flip the slots after the list that holds steps 2 and 4 has run.** This is the existing `REPLACED` and flip machinery, so no slot reads the new copy before it is whole.

### Ordering hazards

- **The submission race of this branch, again.** A list recorded *before* the replacement can still write the old copy, holding it since the record, and be submitted *after* the list holding the step 2 copy. Its write would be lost.
  - Fix: no replacement while an unsubmitted list holds a card write into the texture.
  - That needs a count of unpublished `card_levels` entries per texture, raised at `card_copied` and lowered at `publish`. A list reset without submission must lower it too.
- **The upload-ahead queue:** a job of the old copy in flight must be waited for or called off, as `order_card_write` does for a copy.
- **Levels on demand** (`VICTORY_LEVELS_ON_DEMAND`): the tiles of the copied levels must be mapped in the new copy before step 2.

### Cost

- **Card:** one GPU copy of the old copy's bytes (base 3 of a 2048² BC7 chain: about 85 KB), plus the usual upload of the shown levels, plus both copies alive until the flip.
- **CPU:** the per-texture count on every card copy and publication.

### Without a frame of wrong texels?

Yes, if steps 2 and 4 are in the list that the flip waits for and the hazards above hold. Slots show the old copy (blurred, as now) until then.

### The reviewer's three points (re-review of 63b9282)

1. **Where step 2 runs.** `want_level` runs on the view path, not inside a list, so "the list whose recording made the new copy" often does not exist. Make the old-to-new card copy a prelude job of the next submission that uses the new copy, like `PreludeUpload`. It then runs in submission order, before that list's reads and writes and before the flip. The count of unsubmitted card writes is still needed: it must refuse the replacement while a list recorded before it holds a card write into the old copy, since such a list can be submitted later.
2. **Re-keying WRITTEN** happens under the WRITTEN lock, in the same step as the flip's publication. Otherwise a submission between them decides with old indices against the new copy.
3. **Budget.** Both copies are alive until the flip. Charge the old one to `take_grow`'s budget until it is retired, or a capped texture can grow past the cap at the reload.

### Verdict on C1

- More than a small change: the in-recording copy, the re-keying, the unsubmitted-writes count, and the ahead and on-demand cases.
- Leave mode 3 at "keep the copy" for now.
- The card's line counts how often this happens: `CARD_KEPT[0]`, "views of more levels of copies the card wrote not made anew". Build it if the owner's run shows those counts at the shoreline.

## The counter

**On the card's 5 s line, in modes 1 to 3** (at `0` no record is kept, so nothing is counted). Two kinds of count, now kept apart (the review: they mixed units):

**At the submission, once an upload** (`texture::levels::PARTLY`): uploads of textures the card wrote in part,
- left out with no view showing the title put those levels in its memory;
- left out although one did (mode `1`; mode `3` brings them up);
- brought up from title memory with no such view (mode `2`).

**When asked for while recorded, and left out then, once a list a texture** (`texture::levels::ASKED`):
- with no such view;
- with one (mode `1` only).

**Also:** records of views begun again by the title's card write, those that had widened and those that had not (`resource::SHOWN_RESTARTED`).

Nothing is counted for a texture the card wrote whole.

**In the owner's run at the default (`1`):** at the shoreline stop, "left out although one did" (either kind) measures C2 directly; non-zero means mode 3 would bring those levels up. Non-zero "with no view" while "although one did" stays at 0 means the first view already showed every level (see Limits): go to the sampled prints.

## Fixtures (`texture::levels_tests`)

The mode-3 fixtures' views are written through the device method `descriptor::create_srv` into a descriptor heap (`descriptor::TestHeap`), so the first level is read from the view's own words. The grown fixture also checks that the runtime's own want of every level (as `texture::alias` makes) is no evidence.

**`a_texture_grown_on_the_card_gets_its_streamed_levels`.**

Steps:
1. A 64², 4-level texture with title memory zeros and its host copy made whole.
2. Levels 2 and 3 copied in on the card, then a view from level 2 and a list that samples it.
3. The large levels streamed into title memory (`TITLE2`), then a view from level 0 and a list that samples it.

Expected:
- `0` and `1`: `??CC` (zeros in the large levels; at `1`, the second count is at least 1);
- `2` and `3`: `NNCC` (the streamed bytes; at `3`, the second count is 0).

**`a_bake_target_where_a_grown_texture_was_keeps_out_title_memory`** (M2). The grown texture as above, then at the same place and description a bake target whose title memory is another texture's (`TITLE`): a copy into level 0, then views from 0 and 1. Expected:
- `0` and `1`: `C?CC`;
- `2`: `CTCC` (level 1 from the foreign memory);
- `3`: `CNCC` (level 1 keeps the grown texture's bytes, nothing from title memory).

The record is begun again once (modes 1 to 3).

**`an_upload_of_a_texture_released_before_its_submission_reads_nothing_of_it`** (M1). A committed texture: the upload is recorded, a card copy into it is submitted, the title releases it, then the upload's list is submitted. No read of its record of views at the submission.

**`views_written_per_second`.** The cost where a view is written: see "Cost".

**`a_bake_target_keeps_out_what_title_memory_holds_under_it`.**

Steps:
1. A 64², 4-level texture whose title memory is another texture's (`TITLE`), never written for this one.
2. A copy into level 0, then a view from level 0, then one from level 1 (narrower), then a list that samples it.

Expected:
- `0`, `1` and `3`: `C???` (left out; at `1` and `3`, counted under "no view");
- `2`: `CTTT` (the foreign bytes, counted under "brought up without a view").

The earlier fixtures keep their expectations at `3` as at `1`: no view is made in them, so nothing is shown.

## Limits

**A first view that already shows every level.** If the title writes the grown texture's first view only once every level is there, no view shows more than the first. Mode 3 then does what `1` does, and the shoreline would stay dark. The counter shows this: the shoreline's textures would count under "no view" rather than "although one did". The next evidence to add would be a sampled print of each level the card did not write, taken at the card's first copy into the texture and compared when the upload is decided. A bake target's memory under the levels it does not write is not written for it after the copy, so its prints do not change.

**A title texture the runtime reuses (review M2, fixed).** Textures the title places in its own memory without a resource object are one runtime object per address and description (`PLACED_TEXTURES`). That object is kept for the run, or freed after 120 s idle with `VICTORY_PLACED_LET_GO=1`. So a texture placed later where a grown one was shares its record, and the runtime never learns that a new texture holds the place.
- **The rule (re-review of f12c0dd, N2):** every card write of the title's into a texture begins its record again (`restart_shown`, from `texture::card_copied`). It is counted on the card's line by whether the record had widened or not.
  - A texture the title copies into first, a bake target say, then never takes the record of the texture before it in the same resource as its own, narrow or widened.
  - **What it costs:** a grow whose narrow view the title wrote before it recorded the copy. Its evidence is lost, and it is left out as at `1`: zeros, never another texture's bytes.
  - That loss is counted as a restart of a record that had not widened. If the owner's run shows the shoreline textures there (or "left out with no view"), the next step is the sampled-print evidence below, not another view rule. No rule over views alone tells "narrow view, then copy" (a grow) from "copy, then whole view" (a bake target).
- **Fixtures:**
  - `a_bake_target_where_a_grown_texture_was_keeps_out_title_memory`;
  - `a_bake_target_where_a_narrow_texture_was_keeps_out_title_memory`, which also has the old narrow view resolved again by a draw after the bake's copy;
  - `a_texture_reloaded_copy_first_gets_its_streamed_levels`;
  - `a_texture_reloaded_view_first_loses_its_evidence`.
- **Residue:** a texture placed where a grown one was, that the card does not write, is still taken as shown at `3`. Its title memory is its own, so what comes up is its own bytes; where the card did write the place before, it keeps the old card bytes, at every mode (WRITTEN is sticky across the same reuse).

**A released title texture (review M1, fixed).** An upload names its texture by a pointer that the title can release before the submission. The record of views is now read only with the texture's card record found, under that record's lock (`levels::leaving`, `leaves_all`, `count_partly`). The release takes the record out under the same lock first. Uploads of textures the card never wrote never read it. Fixture: `an_upload_of_a_texture_released_before_its_submission_reads_nothing_of_it`.

**Levels the card writes through another view of the memory (review: not now).** A title that fills the large levels by the card through an alias of their memory (a buffer or unordered-access view) never puts them in title memory, yet its view widens. At `3` they would come up from title memory, which is stale or foreign, where `1` leaves zeros. For the opt-in run: read the picked-writes trace at the shoreline; none of its textures should be among the `placed_over_written` kinds. For the default: exclude textures with such a write recorded, or add the sampled-print evidence.

## Cost

**Mode 3 exists in diagnostics builds only.** A release build's `create_srv` is 64fb69a's by construction: the view is made in place for the record, with no gate and no extra load. The note, its gate and the restarts are compiled out, and `VICTORY_CARD_LEVELS=3` is taken as `1` and said once in the log. The owner's mode-3 stop runs on the diagnostics build.

**Where a view is written (diagnostics builds):** `create_srv` records the view first and only then notes it, where `texture::levels::notes_views()` holds: at `3`, and at `1` for the counter.
- Otherwise (`0` and `2`) it pays one relaxed load and a test of a value read once. The note itself is a cold function apart.
- The note never reads through the title's pointer: it looks the texture up in the table of live title textures, under that table's lock (`resource::note_shown_if_live`).
  - A stale, foreign or made-up pointer is left alone, as `create_srv` always did.
  - The regression test for this is `descriptor::tests::views_die_with_their_resource`.

**Measured:** `views_written_per_second`, per mode.
- It writes 256 textures' views, from levels 0 to 3, into 1024 slots through `create_srv`.
- It compares that against `create_srv` as at 64fb69a (the record alone, the same signature, `create_srv_as_before`), in rounds in turn of the same views and slots.
- A second series of the old method gives the spread from run to run.
- The resolver and draw paths are 64fb69a's code.
- Figures were recorded with the build; they are not reproduced here.

## Recommendation

- **Make `3` the default** once:
  - the two fixtures pass on the card in all four modes, and the existing ones are unchanged at `3`;
  - one gameplay A/B, `1` against `3`, at the shoreline stop and on characters and decals (the faces and the atlas), shows the sand back at `3` and no new foreign bytes.
- **Why:** mode 3 is identical to `1` for every texture without a view of lower levels than its first. It differs only where the title said the bytes are there.
- **If the owner's run at `1` shows the shoreline under "no view":** add the sampled-print evidence before changing the default, since `3` would not help there.
