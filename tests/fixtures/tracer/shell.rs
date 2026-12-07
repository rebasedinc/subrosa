// A build script starts programs through glibc calls to internal `execve`. Tests `system`'s shell and forked-child
// shells through `execl`, `execlp`, and `execle`. Each reads a file outside the package. The shell of `execle` finds
// its file only in the environment of that call. Eleven arguments per list force trailing arguments onto caller
// stacks on x86_64 and aarch64. Each shell checks every argument first. Other hosts start nothing.
#[cfg(target_os = "linux")]
use std::ffi::{CString, c_char};

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn system(command: *const c_char) -> i32;
    fn execl(path: *const c_char, arg: *const c_char, ...) -> i32;
    fn execlp(file: *const c_char, arg: *const c_char, ...) -> i32;
    fn execle(path: *const c_char, arg: *const c_char, ...) -> i32;
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn _exit(status: i32) -> !;
}

fn main() {
    #[cfg(target_os = "linux")]
    {
        let command = CString::new("cat ../system.txt > /dev/null").unwrap();
        // The command ends with a NUL byte.
        assert_eq!(unsafe { system(command.as_ptr()) }, 0);
        let text = |word: &str| CString::new(word).unwrap();
        // `execl` and `execle` name the shell with `..`, so only the shell of `system` is `/bin/sh` in the trace.
        let (shell, sh, run) = (text("/bin/../bin/sh"), text("sh"), text("-c"));
        let check = "test \"$0 $1 $2 $3 $4 $5\" = \"a0 a1 a2 a3 a4 a5\" && head -c0";
        let words = ["a0", "a1", "a2", "a3", "a4", "a5"].map(text);
        let variables = [text("FILE=../execle.txt"), text("PATH=/usr/bin:/bin")];
        let environment = [variables[0].as_ptr(), variables[1].as_ptr(), std::ptr::null()];
        for (start, file) in ["../execl.txt", "../execlp.txt", "\"$FILE\""].iter().enumerate() {
            let script = text(&format!("{check} {file}"));
            let none = std::ptr::null::<c_char>();
            let [a0, a1, a2, a3, a4, a5] = words.each_ref().map(|word| word.as_ptr());
            let (shell, sh, run, script) = (shell.as_ptr(), sh.as_ptr(), run.as_ptr(), script.as_ptr());
            // The child calls only an `exec` function and `_exit`. Each argument ends with a NUL byte, and NULL ends
            // each list.
            unsafe {
                let child = fork();
                if child == 0 {
                    match start {
                        0 => execl(shell, sh, run, script, a0, a1, a2, a3, a4, a5, none),
                        1 => execlp(sh, sh, run, script, a0, a1, a2, a3, a4, a5, none),
                        _ => execle(shell, sh, run, script, a0, a1, a2, a3, a4, a5, none, environment.as_ptr()),
                    };
                    _exit(9);
                }
                let mut status = 0;
                waitpid(child, &mut status, 0);
                assert_eq!(status, 0);
            }
        }
    }
}
