# Shadow window overlap

## Archived sample

The Series S G0 diagnostic reported 3,124 live loose windows at 22:37:17
UTC on November 30. Their summed window widths were 4,952 MiB, and the
union of their guest ranges was 2,632 MiB. The reported difference was
2,320 MiB.
`shadow::memory` counts each window object once. `shadow::window_cover`
unions the lookup keys under a separate lock acquisition. The difference
is approximate because insertion or retirement can separate the two
snapshots. The diagnostic rounds both figures to MiB.

The same group of messages reported 3,403 MiB of window pages with a recorded
copy and 2,198 MiB of window widths previously requested without a length.
It also reported 3,767 MiB of widths with an extra D3D12 resource reference
and 2,952 MiB with an extra shadow reference. A window can belong to both
groups. The reference counters identify windows that may still have
consumers. They do not identify a specific descriptor, recording, or fence.
The copied-page counter records that a page has been refreshed at least
once. Neither the age nor the current contents of the copied pages follow
from this counter.

The archived profile used a 1 MiB grid for sized requests, allowed root
view tails, and selected CPU-mapped card memory automatically. The device
reported GPU upload heaps were available. Around the overlap sample the
video-memory line accounted for 879 MiB in CPU-mapped card windows. The
archived in-place port reported one opened graphics region and one successful
placement, which was a registered buffer. The general in-place and
two-sided loose-window modes were unset and defaulted off for this build.
The archived loose windows therefore had distinct committed D3D12 resources
in the system-memory or GPU-upload class. Their widths describe allocations
covering overlapping guest addresses. Exact D3D12 allocation charges,
physical residency, and reclaimable bytes remain unmeasured by overlap
class.

For a synchronized sample of these same two classes, let `S` be the sum of
system-memory window widths, `U` the guest union across both classes, and
`O` the summed-width overlap across both classes. The overlap within the
system class must be at least `max(0, S - U)` and at most `O`. Summing the
measured within-class overlaps and the intersection of the class unions
gives `O`. The archived video-memory and window measurements were sampled
separately, so use these bounds with a single captured window census.

## Attribution and reuse

| Question | Evidence required |
| --- | --- |
| Do two records identify the same storage? | A stable shadow allocation ID for a committed resource, or backing object and byte interval for an in-place or suballocated resource. A D3D12 resource interface or GPU address alone can name a different view of shared backing. Deduplicate the backing before charging its bytes. |
| Is the guest storage still the same? | The range and its section identity and offset where available, captured with the mapping synchronization already used by the runtime. Record a range-scoped mapping generation through execution. Treat private pages with unavailable physical identity as unknown. |
| Do two copies represent the same contents? | Copied-page generations and coverage, current CPU write or landing state, and the completion of every writer of the observed range. Distinguish an unwatched page, a partial refresh, missing history, and card-only bytes. Matching mapping generations alone leave these cases unresolved. |
| Can the same host view be constructed? | The actual typed, structured or raw binding range, element size or stride, and alignment relative to the chosen resource. Confirm that CPU and GPU writes and the required resource states remain compatible. Lengthless root views and out-of-alignment exact views have separate semantics. |
| Who keeps it alive? | The published descriptor generation and its exact backing, the recorded copies used by each reusable list, and the reads, writes and retirements that reach physical queue fences. A resource can have recorded users with no submitted fence yet. Keep snapshot, copy-back and replay requirements explicit. |

`shadow::find_any` can already reuse an existing covering window for
reads whose list binds the chosen resource and refreshes it directly.
Descriptor publication and refresh use `descriptor::host::buffer_copy`.
Choosing a different covering window on either side would break that
identity. A descriptor reuse test needs a bounded range, a compatible
alignment and state, and a published binding that retains the same
resource through refresh, replay and replacement.

## Superseded root-tail retirement

`VICTORY_RETIRE_ROOT_TAILS=1` lets the sweep retire a shorter root tail
after two seconds and four frames when a live, same-placement copy starts
lower in its cell and ends at the same address. The shorter tail must
start off the sized grid, so no deterministic sized lookup can choose it.
Lengthless root lookups and transient lookups already choose the longer
window in this case. The lookup and descriptor binding rules stay the
same. Each copy keeps its own refresh history and mapping notifications.

The earlier retirement path excludes in-place and two-sided windows,
windows ever declared writable, pending writers, and copies with
snapshots or bytes only on the card. The covering window has an active
shadow owner. The retired window must be held only by its registry entry
and have a sole D3D12 resource reference. Removal uses the ordinary
fence-aware retirement queue. The long tail has an independent lifetime.
If it retires before the next request, the old guest range can need a
new short window and another refresh.

Two isolated RX 9070 XT runs used 16 generated cells and committed
system-memory D3D12 buffers. Each initially created 32 distinct windows.
The fixture kept a closed recording and a separate descriptor-style D3D12
reference alive across the first sweep. Exact GPU readbacks verified the
replay, a decommit and recommit at the same guest address, and the next
lookup after the covering tail was removed. The measurements below are
from the final source and separate processes.

| Metric | Normal policy | Early retirement |
| --- | ---: | ---: |
| Indexed live windows before and after the sweep | 32 → 32 | 32 → 16 |
| Sum of queried D3D12 allocation sizes | 52 → 52 MiB | 52 → 28 MiB |
| Process private commit before and after, bytes | 202,657,792 → 208,756,736 | 201,502,720 → 208,994,304 |
| Additional window after removing one cover | 0 | 1 |
| Queried size of that new allocation | 0 | 1.5 MiB |
| CPU refresh for the first four-byte read after removing the cover | 4 bytes | 4 bytes |

Live D3D12 allocation charges and the operating system's private-commit
totals measure different scopes. Private commit grew in both processes,
and both reached the same initial 52 MiB of indexed window charges. The
CPU refresh writes the shared host buffer directly. While the larger tail
was retained, repeated reads reused that allocation. The fixture
exercises system-memory windows. Title eligibility, GPU-upload heap
savings, and the frequency of recreation remain unknown.

## Next measurement

Use an opt-in diagnostic sample outside the performance window. Collect
the current indexed windows in one bounded snapshot. Record stable backing
IDs, guest ranges, allocation classes, and the holder counts before
acquiring any diagnostic references. Release the window lock before
making D3D12 allocation queries or formatting output. For committed
resources, report the allocation size for the actual resource description.
Account for each distinct backing once. Report system-memory and device
allocation charges separately from process private commit, working set
and DXGI memory usage. Flag an incomplete census instead of extrapolating
from it.

Select one overlapping pair from that sample for range-level tracking.
Record anonymous backing and revision metadata at descriptor publication,
refresh, list recording, enqueue and completion, and retirement. Compare
allocation count and requested bytes, actual allocation charges, upload
bytes and process-memory deltas when running the same bounded workload
with reuse disabled and enabled. Require matching visible output before
counting the difference as a saving. This measurement needs neither
resource payloads nor shader dumps.
