//! Small static programs that do what no tool in the box does. Shared by the recorder's own tests
//! and the L2 test of the microsandbox adapter.

/// A static program whose whole content is `code`: for the 32-bit or the 64-bit x86 system calls.
pub fn elf(bits: u8, code: &[u8]) -> Vec<u8> {
    let (class, machine, base, headers) = match bits {
        32 => (1, 3u16, 0x0804_8000_u64, 52 + 32),
        _ => (2, 62, 0x40_0000, 64 + 56),
    };
    // A field as wide as an address.
    let wide = |elf: &mut Vec<u8>, value: u64| {
        elf.extend(&value.to_le_bytes()[..usize::from(bits) / 8]);
    };
    let size = headers + code.len() as u64;
    let mut elf = vec![
        0x7f, b'E', b'L', b'F', class, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    elf.extend(2u16.to_le_bytes());
    elf.extend(machine.to_le_bytes());
    elf.extend(1u32.to_le_bytes());
    wide(&mut elf, base + headers);
    wide(&mut elf, if bits == 32 { 52 } else { 64 });
    wide(&mut elf, 0);
    elf.extend(0u32.to_le_bytes());
    let sizes = if bits == 32 { [52u16, 32] } else { [64, 56] };
    for half in [sizes[0], sizes[1], 1, 0, 0, 0] {
        elf.extend(half.to_le_bytes());
    }
    // One segment: the whole file, readable and executable.
    elf.extend(1u32.to_le_bytes());
    if bits == 64 {
        elf.extend(5u32.to_le_bytes());
    }
    for value in [0, base, base, size, size] {
        wide(&mut elf, value);
    }
    if bits == 32 {
        elf.extend(5u32.to_le_bytes());
    }
    wide(&mut elf, 0x1000);
    elf.extend(code);
    elf
}

/// A process whose main thread ends at once while another one sleeps for 3 seconds and then ends
/// the process with 7:
///
/// ```text
/// clone(CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD, sp - 4096) || goto thread
/// exit(0)
/// thread: nanosleep({3, 0}, NULL); exit_group(7)
/// ```
pub fn leaderless() -> Vec<u8> {
    elf(
        64,
        &[
            0xb8, 0x38, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x0f, 0x01, 0x00, 0x48, 0x8d, 0xb4, 0x24,
            0x00, 0xf0, 0xff, 0xff, 0x31, 0xd2, 0x45, 0x31, 0xd2, 0x45, 0x31, 0xc0, 0x0f, 0x05,
            0x85, 0xc0, 0x74, 0x09, 0xb8, 0x3c, 0x00, 0x00, 0x00, 0x31, 0xff, 0x0f, 0x05, 0x6a,
            0x00, 0x6a, 0x03, 0x48, 0x89, 0xe7, 0x31, 0xf6, 0xb8, 0x23, 0x00, 0x00, 0x00, 0x0f,
            0x05, 0xb8, 0xe7, 0x00, 0x00, 0x00, 0xbf, 0x07, 0x00, 0x00, 0x00, 0x0f, 0x05,
        ],
    )
}

/// Starts `/bin/true` in a child that has the caller's own parent as its parent:
///
/// ```text
/// clone(CLONE_VM|CLONE_VFORK|CLONE_PARENT|SIGCHLD, sp - 8192) || goto child; exit_group(0)
/// child: execve("/bin/true", {"/bin/true"}, NULL); exit_group(9)
/// ```
pub fn sibling() -> Vec<u8> {
    elf(
        64,
        &[
            0xb8, 0x38, 0x00, 0x00, 0x00, 0xbf, 0x11, 0xc1, 0x00, 0x00, 0x48, 0x89, 0xe6, 0x48,
            0x81, 0xee, 0x00, 0x20, 0x00, 0x00, 0x31, 0xd2, 0x45, 0x31, 0xd2, 0x45, 0x31, 0xc0,
            0x0f, 0x05, 0x85, 0xc0, 0x74, 0x09, 0xb8, 0xe7, 0x00, 0x00, 0x00, 0x31, 0xff, 0x0f,
            0x05, 0x48, 0x8d, 0x3d, 0x1b, 0x00, 0x00, 0x00, 0x6a, 0x00, 0x57, 0x48, 0x89, 0xe6,
            0x31, 0xd2, 0xb8, 0x3b, 0x00, 0x00, 0x00, 0x0f, 0x05, 0xb8, 0xe7, 0x00, 0x00, 0x00,
            0xbf, 0x09, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x2f, 0x62, 0x69, 0x6e, 0x2f, 0x74, 0x72,
            0x75, 0x65, 0x00,
        ],
    )
}
