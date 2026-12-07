//! Kernel faults for native process, network, and scheduler proofs.

/// Makes each later system call `call` of this thread, and of each thread that it starts, fail with EPERM. With
/// `second`, only a call whose second argument is `second` fails.
pub(crate) fn deny(call: libc::c_long, second: Option<u32>) {
    let statement = |code, k| libc::sock_filter { code, jt: 0, jf: 0, k };
    let branch = |k, skip| libc::sock_filter {
        code: 0x15,
        jt: 0,
        jf: skip,
        k,
    };
    // `seccomp_data` holds the number of the call at 0, and the second argument at 24.
    let skip = if second.is_some() { 3 } else { 1 };
    let mut filter = vec![
        statement(0x20, 0),
        branch(u32::try_from(call).expect("a system call number fits u32"), skip),
    ];
    if let Some(second) = second {
        filter.extend([statement(0x20, 24), branch(second, 1)]);
    }
    filter.extend([
        statement(
            0x06,
            libc::SECCOMP_RET_ERRNO | u32::try_from(libc::EPERM).expect("an error number fits u32"),
        ),
        statement(0x06, libc::SECCOMP_RET_ALLOW),
    ]);
    let program = libc::sock_fprog {
        len: u16::try_from(filter.len()).expect("a filter length fits u16"),
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the program names the live filter array. The filter denies only `call` in this thread.
    #[expect(unsafe_code, reason = "a kernel fault at a system call boundary")]
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        assert_eq!(
            libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &raw const program),
            0
        );
    }
}
