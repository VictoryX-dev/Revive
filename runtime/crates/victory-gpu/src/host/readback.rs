/// Coalesce only consecutive copies of adjacent bytes from the same
/// resource into adjacent destinations. Preserve the byte and command
/// order, including overlapping or repeated ranges.
pub(super) fn regions<T>(
    pieces: &[(T, usize, usize, u64)],
    same_source: impl Fn(&T, &T) -> bool,
) -> impl Iterator<Item = (&T, usize, usize, u64)> {
    let mut pieces = pieces.iter().peekable();
    std::iter::from_fn(move || {
        let (source, from, end, dest) = pieces.next()?;
        let mut end = *end;
        while let Some((next, lo, hi, at)) = pieces.peek() {
            if *lo != end || *at != *dest + (end - *from) as u64 || !same_source(source, next) {
                break;
            }
            end = *hi;
            pieces.next();
        }
        Some((source, *from, end, *dest))
    })
}

#[cfg(test)]
mod tests {
    use super::regions;

    #[test]
    fn joins_only_adjacent_ranges_of_the_same_resource_and_destination() {
        let pieces = [
            (0, 16, 32, 0),
            (0, 32, 36, 16),
            (0, 40, 48, 20), // Source gap.
            (0, 48, 56, 32), // Destination gap.
            (1, 56, 60, 40), // Different source.
            (1, 58, 64, 44), // Source overlap.
            (1, 64, 68, 50),
        ];
        let found: Vec<_> = regions(&pieces, PartialEq::eq).map(|(key, a, b, at)| (*key, a, b, at)).collect();
        assert_eq!(found, [(0, 16, 36, 0), (0, 40, 48, 20), (0, 48, 56, 32), (1, 56, 60, 40), (1, 58, 68, 44)]);
    }

    #[test]
    fn preserves_every_byte_and_destination_write_order() {
        let mut seed = 7u64;
        let mut next = |range: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((seed >> 32) % range) as usize
        };
        for count in [0, 1, 10, 200, 1_000] {
            let mut pieces = Vec::new();
            let (mut source, mut from, mut dest) = (0, 0, 0);
            for _ in 0..count {
                if next(5) == 0 {
                    (source, from, dest) = (next(16), next(200), next(200) as u64);
                }
                let bytes = 1 + next(64);
                pieces.push((source, from, from + bytes, dest));
                from += bytes;
                dest += bytes as u64;
            }
            let bytes = |source, from, end, dest| (from..end).enumerate().map(move |(i, offset)| (source, offset, dest + i as u64));
            let expected: Vec<_> = pieces.iter().flat_map(|&(source, a, b, at)| bytes(source, a, b, at)).collect();
            let found: Vec<_> = regions(&pieces, PartialEq::eq).flat_map(|(&source, a, b, at)| bytes(source, a, b, at)).collect();
            assert_eq!(found, expected);
        }
    }

    #[test]
    fn coalesced_d3d12_readback_matches_individual_commands() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::System::Threading::CreateEventW;
        use windows::core::Interface;

        const PIECE: usize = 4 << 10;
        const COUNT: usize = 256;
        const BYTES: usize = PIECE * COUNT;
        let Some(host) = super::super::host() else {
            eprintln!("D3D12 unavailable; readback fixture skipped");
            return;
        };
        let (first, first_data) = host.upload_buffer(BYTES as u64).expect("first source");
        let (second, second_data) = host.upload_buffer(BYTES as u64).expect("second source");
        let (destination, output) = host.shared_buffer(BYTES as u64).expect("CPU-readable destination");
        let payload = |source, offset: usize| ((offset / PIECE + source * 117) % 251) as u8;
        // SAFETY: both resource mappings are live and exclusively ours.
        unsafe {
            for offset in 0..BYTES {
                *first_data.add(offset) = payload(0, offset);
                *second_data.add(offset) = payload(1, offset);
            }
        }
        let pieces: Vec<_> = (0..COUNT).map(|i| {
            let source = i / 8 % 2;
            let from = i * PIECE;
            (source, from, from + PIECE, from as u64)
        }).collect();
        let sources = [&first, &second];
        // SAFETY: all resources, fences and lists remain live until the
        // corresponding submission has completed. Both queues are private.
        unsafe {
            for kind in [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COPY] {
                let queue: ID3D12CommandQueue = host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: kind, ..Default::default()
                }).expect("private queue");
                let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
                let event = CreateEventW(None, false, false, None).expect("event");
                let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind).expect("allocator");
                let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &allocator, None).expect("list");
                let native = list.cast::<ID3D12CommandList>().expect("native list");
                let mut baseline = Vec::new();
                for index in 0..2 {
                    if index != 0 {
                        allocator.Reset().expect("recycle completed allocator");
                        list.Reset(&allocator, None).expect("reset list");
                    }
                    let mut commands = 0;
                    for (&source, from, to, at) in regions(&pieces, |a, b| index != 0 && a == b) {
                        list.CopyBufferRegion(&destination, at, sources[source], from as u64, (to - from) as u64);
                        commands += 1;
                    }
                    list.Close().expect("close list");
                    queue.ExecuteCommandLists(&[Some(native.clone())]);
                    queue.Signal(&fence, index + 1).expect("enqueue completion");
                    super::super::wait_relay_fetch(&fence, index + 1, event).expect("completed copy");
                    let found = std::slice::from_raw_parts(output, BYTES);
                    if index == 0 {
                        assert_eq!(commands, COUNT);
                        assert!(found.iter().enumerate().all(|(n, &byte)| byte == payload(n / PIECE / 8 % 2, n)));
                        baseline.extend_from_slice(found);
                    } else {
                        assert_eq!(commands, COUNT / 8);
                        assert_eq!(found, baseline);
                    }
                }
                windows::Win32::Foundation::CloseHandle(event).expect("close event");
            }
        }
    }
}
