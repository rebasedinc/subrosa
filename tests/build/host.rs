//! The tools of each host that a build drives: the MSVC entry, MSBuild, and the linker of the toolchain.

#[cfg(windows)]
use super::Scratch;
#[cfg(windows)]
use super::json::Json;
#[cfg(windows)]
use super::manifest;
#[cfg(windows)]
use super::pinned;
#[cfg(windows)]
use super::scratch;
#[cfg(windows)]
use std::fs;
#[cfg(windows)]
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::process::Command;

/// The native entry decodes compiler responses and keeps linker controls separate from file paths. rustc writes the
/// inputs of a link into a temporary directory of the output directory, which it names with the prefix `rustc`. An
/// output whose name starts with `rustc` keeps its path. A workspace-relative response must reach the same linker as an
/// absolute response. Catches reversed UTF-16 units, a missing BOM check, a project file mistaken for the linker
/// flavor, and such an output taken for the temporary directory (SR5016). Oracle: literal LLVM arguments and UTF-16
/// output. An incomplete unit and a missing file fail with SR5016.
#[cfg(windows)]
#[test]
fn the_msvc_entry_keeps_native_response_arguments() {
    use std::ffi::OsString;
    let root = scratch::Scratch::new("msvc-response").unwrap();
    let project = root.join("project space");
    let store = project.join("store");
    let out = store.join("out").join("action");
    let temporary = out.join("rustc-random");
    let dependency = store.join("out/producer-1/libdep-0123456789abcdef.rlib");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&temporary).unwrap();
    fs::create_dir_all(dependency.parent().unwrap()).unwrap();
    fs::write(&dependency, b"archive").unwrap();
    fs::write(project.join("link"), b"not a linker operand").unwrap();
    fs::write(temporary.join("symbols.o"), b"").unwrap();
    let response = temporary.join("arguments");
    let packed = out.join(".sr-link.rsp");
    let linker = Path::new(pinned::sysroot()).join("lib/rustlib/x86_64-pc-windows-msvc/bin/rust-lld.exe");
    let invoke = |json: bool, path: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sr"));
        command
            .current_dir(&project)
            .env_clear()
            .env("SUBROSA_MSVC_LINKER", &linker)
            .env("SUBROSA_MSVC_OUT", &out)
            .env("SUBROSA_MSVC_STORE", &store);
        for name in ["SystemRoot", "PATH", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        if json {
            command.args(["--format", "json"]);
        }
        let mut at = OsString::from("@");
        at.push(path);
        command.arg(at).output().unwrap()
    };
    let text = format!(
        "--sr-msvc-linker -flavor link /help \"{}\"\n\"{}\"\n\"\"\n\"/OUT:{}\"\n",
        temporary.join("symbols.o").display(),
        dependency.display(),
        out.join("rustc-0123456789abcdef.exe").display()
    );
    let expected = format!(
        "\"/help\"\n\".sr-link-input\\symbols.o\"\n\".sr-link-libraries\\libdep-0123456789abcdef.rlib\\libdep-0123456789abcdef.rlib\"\n\"\"\n\"/OUT:rustc-0123456789abcdef.exe\"\n\"/Brepro\"\n\"/pdbsourcepath:{}\"\n",
        project.display()
    );
    let expected: Vec<_> = [255, 254]
        .into_iter()
        .chain(expected.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let units: Vec<_> = text.encode_utf16().collect();
    let little: Vec<_> = [255, 254]
        .into_iter()
        .chain(units.iter().flat_map(|unit| unit.to_le_bytes()))
        .collect();
    let big: Vec<_> = [254, 255]
        .into_iter()
        .chain(units.iter().flat_map(|unit| unit.to_be_bytes()))
        .collect();
    let utf8 = [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat();
    let relative = response.strip_prefix(&project).unwrap();
    for (bytes, path) in [(little, response.as_path()), (big, relative), (utf8, relative)] {
        fs::write(&response, bytes).unwrap();
        let result = invoke(false, path);
        assert_eq!(
            result.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(&packed).unwrap(), expected);
        fs::remove_file(&packed).unwrap();
        fs::remove_dir(out.join(".sr-link-input")).unwrap();
    }
    fs::write(&response, [255, 254, 34]).unwrap();
    let result = invoke(true, relative);
    assert_eq!(result.status.code(), Some(1));
    let shown = Json::parse(std::str::from_utf8(&result.stdout).unwrap());
    assert_eq!(shown.get("code").text(), "SR5016");
    assert_eq!(
        shown.get("notes").texts(),
        ["the MSVC response has an incomplete UTF-16 unit"]
    );
    fs::remove_file(&response).unwrap();
    let result = invoke(true, relative);
    assert_eq!(result.status.code(), Some(1));
    let shown = Json::parse(std::str::from_utf8(&result.stdout).unwrap());
    assert_eq!(shown.get("code").text(), "SR5016");
    assert!(shown.get("notes").texts()[0].contains("(os error 2)"));
}

/// Contract (the traced inputs of an action): a file that a build script writes in its own output directory is no
/// input of its run, also when a tool looks for it by the 8.3 short name of that directory first. Catches a run that
/// takes the absent file as an input, and then fails with SR5012 and SR5032 when it writes the file by its long name:
/// `cl.exe` names each object of the feature probes of aws-lc-sys 0.47 below `OUT_DIR` by the short name, so `reqwest`
/// failed under sr where Cargo builds (task 07, defect 11). Oracle: `cmd`, which gives the short name of the directory
/// (`%~sI`), and the rule that an output of a run is no input of it. The store of the scratch is on the volume of
/// TEMP, which keeps short names.
#[cfg(windows)]
#[test]
fn a_build_script_looks_for_its_output_by_its_short_name() {
    let scratch = Scratch::new("short-name");
    let script = "fn main() {\n    \
                  let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  let short = std::process::Command::new(\"cmd\")\n        \
                  .arg(\"/c\")\n        \
                  .raw_arg(format!(\"for %I in (\\\"{out}\\\") do @echo %~sI\"))\n        \
                  .output()\n        \
                  .unwrap();\n    \
                  let short = String::from_utf8(short.stdout).unwrap().trim().to_owned();\n    \
                  assert_ne!(short, out, \"the volume keeps no short name\");\n    \
                  assert!(!std::path::Path::new(&short).join(\"feature-probe.obj\").exists());\n    \
                  std::fs::write(std::path::Path::new(&out).join(\"feature-probe.obj\"), b\"probe\").unwrap();\n}\n";
    scratch.write(
        "util/build.rs",
        &format!("use std::os::windows::process::CommandExt;\n\n{script}"),
    );
    let output = scratch.sr(&["check", "-p", "util"]);
    assert_eq!(output.status.code(), Some(0));
}

/// Windows environment names ignore case. Each compile and link gets the variables of the host that it needs under
/// each case of their names. Catches an exact-case lookup of a variable of the host. Oracle: the two literal fixture
/// crates build and print `hi`.
#[cfg(windows)]
#[test]
fn a_build_reads_host_variables_without_case() {
    let scratch = Scratch::new("host-case");
    let mut command = scratch.command(&["run", "-p", "app"]);
    let variables: Vec<_> = command
        .get_envs()
        .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
        .collect();
    command.env_clear();
    for (name, value) in variables {
        command.env(name.to_ascii_uppercase(), value);
    }
    let output = command.output().unwrap();
    assert_eq!(
        (output.status.code(), output.stdout),
        (Some(0), b"hi\n".to_vec()),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Contract: a build script that runs the C++ build of MSBuild runs as Cargo runs it. CMake with a Visual Studio
/// generator runs such a build to find its C compiler, and reads the path that the post-build event prints. The C++
/// targets take the host architecture of their tools from `PROCESSOR_ARCHITECTURE`. The file tracker of MSBuild needs
/// `windir` to start a 32-bit tool. Catches a run that gets neither variable: its build fails with TRK0002, and CMake
/// then finds no C compiler. Catches a run that gets one of the two: the default build takes the 32-bit tools, or the
/// build with the 32-bit tools fails. Oracle: the layout of the Visual Studio that MSBuild comes from, as Cargo runs
/// the same script: `bin\Hostx64\x64\cl.exe` by default, and `bin\Hostx86\x64\cl.exe` with
/// `PreferredToolArchitecture=x86`.
#[cfg(windows)]
#[test]
fn a_build_script_runs_the_cpp_build_of_msbuild_as_cargo_runs_it() {
    let studio = studio();
    let version = fs::read_to_string(studio.join(r"VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt")).unwrap();
    let tools = studio.join(r"VC\Tools\MSVC").join(version.trim()).join("bin");
    let msbuild = studio.join(r"MSBuild\Current\Bin\amd64\MSBuild.exe");
    let scratch = Scratch::new("msbuild");
    scratch.root(&["cpp"], "");
    scratch.write("cpp/subrosa.toml", "[package]\nname = \"cpp\"\n");
    // The parts of the compiler identification project of CMake that choose and start the compiler.
    scratch.write(
        "cpp/CompilerIdC.vcxproj",
        r#"<Project DefaultTargets="Build" xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <ItemGroup Label="ProjectConfigurations">
    <ProjectConfiguration Include="Debug|x64">
      <Configuration>Debug</Configuration>
      <Platform>x64</Platform>
    </ProjectConfiguration>
  </ItemGroup>
  <Import Project="$(VCTargetsPath)\Microsoft.Cpp.Default.props" />
  <PropertyGroup Label="Configuration">
    <ConfigurationType>Application</ConfigurationType>
    <PlatformToolset>$(DefaultPlatformToolset)</PlatformToolset>
  </PropertyGroup>
  <Import Project="$(VCTargetsPath)\Microsoft.Cpp.props" />
  <ItemDefinitionGroup>
    <PostBuildEvent>
      <Command>for %%i in (cl.exe) do %40echo CMAKE_C_COMPILER=%%~$PATH:i</Command>
    </PostBuildEvent>
  </ItemDefinitionGroup>
  <ItemGroup>
    <ClCompile Include="CMakeCCompilerId.c" />
  </ItemGroup>
  <Import Project="$(VCTargetsPath)\Microsoft.Cpp.targets" />
</Project>
"#,
    );
    scratch.write("cpp/CMakeCCompilerId.c", "int main(void) { return 0; }\n");
    // A build script as CMake runs the build: in a directory of its own, with the default tools and with 32-bit tools.
    let script = r#"use std::{env, fs, path::Path, process::Command};

fn main() {
    let package = env::var("CARGO_MANIFEST_DIR").unwrap();
    for (name, host) in [("HOST64", None), ("HOST32", Some("/p:PreferredToolArchitecture=x86"))] {
        let dir = Path::new(&env::var("OUT_DIR").unwrap()).join(name);
        fs::create_dir_all(&dir).unwrap();
        for file in ["CompilerIdC.vcxproj", "CMakeCCompilerId.c"] {
            fs::copy(Path::new(&package).join(file), dir.join(file)).unwrap();
        }
        let output = Command::new(MSBUILD)
            .args(["CompilerIdC.vcxproj", "/p:Configuration=Debug", "/p:Platform=x64", "/v:n"])
            .args(host)
            .current_dir(&dir)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let compiler = text.lines().find_map(|line| line.trim().strip_prefix("CMAKE_C_COMPILER="));
        println!("cargo::rustc-env={name}={}", compiler.unwrap_or_else(|| panic!("{text}")));
    }
}
"#;
    scratch.write("cpp/build.rs", &script.replace("MSBUILD", &format!("{msbuild:?}")));
    scratch.write(
        "cpp/src/main.rs",
        "fn main() {\n    println!(\"{}\\n{}\", env!(\"HOST64\"), env!(\"HOST32\"));\n}\n",
    );
    let mut command = scratch.command(&["run", "-p", "cpp"]);
    // Each process of a Windows host gets these variables.
    for name in ["PROCESSOR_ARCHITECTURE", "windir"] {
        command.env(name, std::env::var_os(name).unwrap());
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let compiler = |host: &str| tools.join(host).join(r"x64\cl.exe").display().to_string();
    // Windows paths ignore case, and MSBuild prints a path in a case of its own.
    assert_eq!(
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).to_lowercase()
        ),
        (
            Some(0),
            format!("{}\n{}\n", compiler("Hostx64"), compiler("Hostx86")).to_lowercase()
        ),
        "{stderr}"
    );
}

/// The Visual Studio with the C++ tools of the host, which vswhere names.
#[cfg(windows)]
fn studio() -> PathBuf {
    let vswhere =
        Path::new(&std::env::var("ProgramFiles(x86)").unwrap()).join("Microsoft Visual Studio/Installer/vswhere.exe");
    let found = Command::new(vswhere)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
        ])
        .args(["-property", "installationPath"])
        .output()
        .unwrap();
    PathBuf::from(String::from_utf8(found.stdout).unwrap().trim())
}

/// Contract: no worker node of a build of MSBuild with `/m` outlives its action, as
/// CMake with a Visual Studio generator runs such a build. A build script builds a project on a worker node, then waits
/// at most 60 s for each other process of the job of its action. Catches a node that MSBuild keeps for a later build:
/// one ran 25 s after `sr build` ended (2026-11-15), and before that the end of its action killed it. Oracle: MSBuild,
/// whose node ends with its build when `MSBUILDDISABLENODEREUSE` is `1`, and a node that it keeps waits for 15 minutes.
#[cfg(windows)]
#[test]
fn no_worker_node_of_msbuild_outlives_its_action() {
    let msbuild = studio().join(r"MSBuild\Current\Bin\amd64\MSBuild.exe");
    let scratch = Scratch::new("nodes");
    scratch.write(
        "util/node.proj",
        "<Project DefaultTargets=\"Build\"><Target Name=\"Build\" /></Project>\n",
    );
    let script = r#"use std::{ffi::c_void, process::Command};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryInformationJobObject(job: *mut c_void, class: i32, info: *mut c_void, len: u32, out: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> *mut c_void;
    fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
}

fn main() {
    // With no node of its own, MSBuild builds each project on a worker node.
    let status = Command::new(MSBUILD_EXE)
        .args(["node.proj", "/m:1", "/nologo"])
        .env("MSBUILDNOINPROCNODE", "1")
        .status()
        .unwrap();
    assert!(status.success());
    // JOBOBJECT_BASIC_PROCESS_ID_LIST of the job of this process: two counts, then each process ID.
    let mut list = [0usize; 64];
    let size = u32::try_from(size_of_val(&list)).unwrap();
    // SAFETY: a null job names the job of this process, and the call writes at most `size` bytes.
    let listed = unsafe {
        QueryInformationJobObject(std::ptr::null_mut(), 3, list.as_mut_ptr().cast(), size, std::ptr::null_mut())
    };
    assert_ne!(listed, 0, "{}", std::io::Error::last_os_error());
    let ids = list[0] >> 32;
    for &id in &list[1..=ids] {
        let id = u32::try_from(id).unwrap();
        // SAFETY: a process that ended gives no handle. SYNCHRONIZE lets the wait take the handle.
        let process = unsafe { OpenProcess(0x0010_0000, 0, id) };
        if id != std::process::id() && !process.is_null() {
            // SAFETY: the handle came from OpenProcess.
            assert_eq!(unsafe { WaitForSingleObject(process, 60_000) }, 0, "process {id} outlives its build");
        }
    }
}
"#;
    scratch.write("util/build.rs", &script.replace("MSBUILD_EXE", &format!("{msbuild:?}")));
    let built = scratch.sr(&["build"]);
    assert_eq!(built.status.code(), Some(0));
}

/// A Windows action gets the MSBuild defaults or the settings of its root, even with lowercase keys.
/// The default telemetry opt-out prevents changes to the shared queue from invalidating a C++ build.
#[cfg(windows)]
#[test]
fn a_windows_action_gets_the_msbuild_settings_of_its_root() {
    let scratch = Scratch::new("msbuild-env");
    scratch.write(
        "util/build.rs",
        r#"fn main() {
    let get = |key| std::env::var(key).unwrap_or_default();
    let workers = get("MSBUILDDISABLENODEREUSE");
    let telemetry = get("MSBUILD_TELEMETRY_OPTOUT");
    println!("cargo::rustc-env=SETTINGS={workers}|{telemetry}");
}"#,
    );
    scratch.write(
        "util/src/lib.rs",
        r#"pub fn greet() -> &'static str { env!("SETTINGS") }"#,
    );
    let run = |env: &str| {
        let root = manifest(&["util", "app"], env);
        scratch.write("subrosa.toml", &root);
        let output = scratch.sr(&["run", "-p", "app"]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(run(""), "1|1\n");
    let settings = "\n[env]\nmsbuilddisablenodereuse = '0'\nmsbuild_telemetry_optout = '0'\n";
    assert_eq!(run(settings), "0|0\n");
}

/// Contract: on an MSVC host, a doctest links with the lld of the toolchain, as each compile of its crate does. Catches
/// a doctest that `link.exe` links: its telemetry child `vctip.exe` can outlive rustdoc, so by chance `sr test` warns
/// that the doctests left a process running (SR5039), and a test of the exact warnings of `sr test` fails (the Windows
/// gate, 2026-11-18). Oracle: the PE format, by hand: `link.exe` writes its Rich header between the DOS stub and the PE
/// header, and lld writes none. The doctest and the unit test of the library each read their own program, and pass.
#[cfg(windows)]
#[test]
fn a_doctest_links_with_the_lld_of_the_toolchain_as_its_crate_does() {
    let scratch = Scratch::new("doctest-linker");
    let unlinked = "let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();\n\
                    let header = u32::from_le_bytes(program[0x3c..0x40].try_into().unwrap()) as usize;\n\
                    assert!(!program[..header].windows(4).any(|word| word == b\"Rich\"));\n";
    let doctest: String = unlinked.lines().map(|line| format!("/// {line}\n")).collect();
    scratch.write(
        "util/src/lib.rs",
        &format!(
            "/// ```\n{doctest}/// ```\npub fn greet() -> &'static str {{\n    \"hi\"\n}}\n\n\
             #[test]\nfn lld() {{\n{unlinked}}}\n"
        ),
    );
    let output = scratch
        .command(&["--format", "json", "test", "-p", "util"])
        .output()
        .unwrap();
    let mut cases: Vec<String> = (String::from_utf8(output.stdout).unwrap().lines())
        .map(Json::parse)
        .filter(|record| record.get("type").text() == "case")
        .map(|record| format!("{} {}", record.get("name").text(), record.get("outcome").text()))
        .collect();
    cases.sort();
    let passed = vec![
        "lld passed".to_owned(),
        r"util\src\lib.rs - greet (line 1) passed".to_owned(),
    ];
    assert_eq!((output.status.code(), cases), (Some(0), passed));
}

/// Contract: a traced process starts subrosa with no tracer in it, so no process writes into the memory of
/// subrosa. subrosa loads the tracer itself, and its parent names its record by the ID and the creation time of subrosa. This holds
/// for subrosa as `$CARGO` and as the MSVC linker, whose run then keeps its result. A subrosa without its parent scope
/// writes no record, so the run that started it keeps no result and names why. Catches a tracer that enters subrosa, which
/// Defender quarantines as `Behavior:Win32/DefenseEvasion.A!ml`. Catches a missing record of
/// subrosa that leaves a run tool-bound, which keys nothing that the children of subrosa read. Oracle: each build script starts
/// `$CARGO`, which is subrosa, then finds the record with that child's process ID.
#[cfg(windows)]
#[test]
fn a_traced_process_starts_sr_with_no_tracer_in_it() {
    let scratch = Scratch::new("own-trace");
    let root = manifest(&["own", "cleared"], "");
    scratch.write("subrosa.toml", &root);
    let script = |before: &str| {
        format!(
            "use std::{{env, fs, process::Command}};\n\nfn main() {{\n    \
             let mut cargo = Command::new(env::var_os(\"CARGO\").unwrap());\n    {before}\
             let mut child = cargo.arg(\"--version\").spawn().unwrap();\n    \
             let token = format!(\".p{{}}-\", child.id());\n    \
             assert!(child.wait().unwrap().success());\n    \
             let dir = env::temp_dir().parent().unwrap().join(\"reports\");\n    \
             let own = (fs::read_dir(dir).unwrap().flatten())\n        \
             .filter(|entry| entry.file_name().to_string_lossy().contains(&token))\n        \
             .count();\n    println!(\"cargo::rustc-env=OWN={{own}}\");\n}}\n"
        )
    };
    scratch.write("own/subrosa.toml", "[package]\nname = \"own\"\n");
    scratch.write("own/build.rs", &script(""));
    scratch.write(
        "own/src/main.rs",
        "fn main() {\n    println!(\"{}\", env!(\"OWN\"));\n}\n",
    );
    scratch.write("cleared/subrosa.toml", "[package]\nname = \"cleared\"\n");
    scratch.write(
        "cleared/build.rs",
        &script("cargo.env_remove(\"SUBROSA_JOBSERVER\");\n    "),
    );
    scratch.write("cleared/src/lib.rs", "pub const OWN: &str = env!(\"OWN\");\n");
    // Runs a build, and gives why each compile and run of a build script ran.
    let build = || {
        let output = scratch.sr(&["build"]);
        assert_eq!(output.status.code(), Some(0));
        let mut why = scratch.why_scripts_ran();
        why.sort();
        why
    };
    assert_eq!(build(), ["ran, because it has no earlier result"; 4]);
    let own = Command::new(scratch.0.join("target/debug/own.exe")).output().unwrap();
    assert_eq!((own.status.code(), own.stdout), (Some(0), b"1\n".to_vec()));
    // The link of `own`, the run of its build script, and each compile keep their results. The run of `cleared` keeps
    // none.
    assert_eq!(
        build(),
        ["ran, because its last run was not tracked: `sr.exe` wrote no record"]
    );
}

/// An interpreter with no record can outlive its temporary script. The parent must report that start
/// together with the other gaps. Two identical contexts need one run, even when no later command can reuse it.
/// `osascript` has entitlements, and `ps` gains privileges, so neither one loads the tracer.
#[cfg(target_os = "macos")]
#[test]
fn a_check_reports_the_missing_children_of_a_deleted_script() {
    let scratch = super::Scratch::new("missing-children");
    scratch.root(&["app", "util"], "[policy]\nunify-exempt = [\"*\"]\n");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\npublish = true\n\n[deps]\nutil = true\n",
    );
    scratch.write(
        "util/build.rs",
        r##"use std::{env, fs, os::unix::fs::PermissionsExt, process::Command};
fn main() {
    let path = std::path::PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("temporary");
    fs::write(&path, "#!/usr/bin/osascript\nreturn\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Command::new(&path).status().unwrap().success());
    fs::remove_file(path).unwrap();
    for _ in 0..2 {
        assert!(Command::new("/bin/ps").arg("-A").output().unwrap().status.success());
    }
}"##,
    );
    for expected in [vec![Some(true), Some(true)], vec![Some(true)]] {
        let out = scratch.sr(&["check", "--all-contexts", "-p", "app", "--format", "json"]);
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8(out.stdout).unwrap();
        let mut labels = Vec::new();
        let mut starts = Vec::new();
        for line in text.lines() {
            let row = super::json::Json::parse(line);
            if row.get("type").text() == "context" {
                labels.push(row.get("isolated") == &super::json::Json::Bool(true));
            } else if row.get("type").text() == "event"
                && row.get("event").text() == "start"
                && row.get("crate").text() == "build-script-build"
            {
                starts.push(labels.last().copied());
            }
        }
        assert_eq!(labels, [true, false]);
        // The first command also compiles the script. Only its run starts in the second command.
        assert_eq!(starts, expected);
    }
    let [reason]: [String; 1] = scratch.why_scripts_ran().try_into().unwrap();
    assert!(reason.contains("package `util` has missing process records"));
    assert!(reason.contains("/temporary` with interpreter `/usr/bin/osascript`"));
    assert_eq!(
        reason
            .matches("`build_script_build` started `/bin/ps`")
            .collect::<Vec<_>>(),
        ["`build_script_build` started `/bin/ps`"]
    );
}

/// The build script of the package `made` of [`a_build_reads_the_store_only_for_an_action_whose_inputs_changed`]. Its
/// run is not tracked, so it runs in each build. It writes `$OUT_DIR/value.rs` from `value.txt`.
pub(super) const UNTRACKED: &str = r#"fn main() {
    untracked();
    let value = std::fs::read_to_string("value.txt").unwrap();
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(format!("{out}/value.rs"), format!("pub const VALUE: &str = {:?};\n", value.trim())).unwrap();
}

// A walk of the C library leaves the record of the run with a missed event.
#[cfg(unix)]
fn untracked() {
    use std::ffi::{CString, c_char, c_int, c_void};
    unsafe extern "C" {
        fn nftw(dir: *const c_char, each: *const c_void, open: c_int, flags: c_int) -> c_int;
    }
    extern "C" fn each(_: *const c_char, _: *const c_void, _: c_int, _: *const c_void) -> c_int {
        0
    }
    let dir = CString::new(std::env::var("CARGO_MANIFEST_DIR").unwrap()).unwrap();
    assert_eq!(unsafe { nftw(dir.as_ptr(), each as *const c_void, 8, 1) }, 0);
}

// A subrosa without its parent scope writes no record.
#[cfg(windows)]
fn untracked() {
    let mut cargo = std::process::Command::new(std::env::var_os("CARGO").unwrap());
    assert!(cargo.arg("--version").env_remove("SUBROSA_JOBSERVER").status().unwrap().success());
}
"#;
