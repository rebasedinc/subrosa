//! The `sr` command and its one runtime root.

use std::{env, process::ExitCode};

use subrosa::{cli, diagnostic::Diagnostic, sys::rt::Runtime};

fn main() -> ExitCode {
    #[cfg(unix)]
    subrosa::sys::tracer::own();
    #[cfg(unix)]
    if let Some(exit) = subrosa::sys::process::helper() {
        return exit;
    }
    #[cfg(windows)]
    let programs = subrosa::sys::process::trace_self();
    #[cfg(windows)]
    subrosa::sys::tracer::own();
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let Some(exit) = subrosa::sys::rt::admission_role(&args) {
        return exit;
    }
    #[cfg(windows)]
    if let [role, page] = &args[..]
        && role == subrosa::sys::process::OPEN
    {
        subrosa::sys::process::opened(std::path::Path::new(page));
    }
    #[cfg(any(target_os = "macos", windows))]
    if let Some(program) = env::args_os().next()
        && let Some(exit) = subrosa::exec::linker_entry(std::path::Path::new(&program), &args)
    {
        return exit;
    }
    #[cfg(target_os = "linux")]
    if let Some(exit) = subrosa::sys::process::supervise::enter(&args) {
        return exit;
    }
    if let Some(exit) = subrosa::exec::programs::serve(
        &args,
        #[cfg(windows)]
        programs,
    ) {
        return exit;
    }
    if let Some(code) = subrosa::view::cargo::serve(&args) {
        return ExitCode::from(code);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if let Some(command) = args.first().filter(|command| *command == "fmt" || *command == "lsp") {
        subrosa::sys::small_heaps(command == "lsp");
    }
    cli::report_panics();
    let runtime = match Runtime::for_machine() {
        Ok(runtime) => runtime,
        Err(error) => {
            let diagnostic = Diagnostic::error("SR9001", format!("cannot start the runtime: {error}"));
            return cli::error(&args, &diagnostic);
        }
    };
    let exit = runtime.run(async |context| cli::main(context, &args).await);
    let _delegation = match runtime.retain_delegation(matches!(&exit, cli::Exit::Run(_))) {
        Ok(guard) => guard,
        Err(error) => {
            return cli::error(
                &args,
                &Diagnostic::error(
                    "SR5023",
                    format!("cannot retain the inherited CPU reservation: {error}"),
                ),
            );
        }
    };
    drop(runtime);
    cli::end(&args, exit)
}
