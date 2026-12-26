# Check target support

Before you deploy, see which targets we compiled, linked and ran.

We built and ran both Linux GNU versions on glibc 2.43 for x64 and ARM64.
We also cross-compiled the [portable build examples](build-for-a-target.md) and related fixtures on Apple Silicon.

| Fixture | What we verified |
| --- | --- |
| Linux GNU x64 and ARM64 with glibc 2.17 and 2.44 | Linked and inspected both versions on each architecture. We did not run them on glibc 2.17 or 2.44. |
| Linux musl x64 and ARM64 | Inspected both static executables and ran each on its own architecture. |
| `wasm32-wasip1` | Linked and ran with Wasmtime. |
| macOS Apple Silicon, Intel and `universal2-apple-darwin` | Linked and inspected both slices. Ran both the separate and combined executables natively and through Rosetta. |
| ARM64 Linux with a host macro, build script or freestanding C or C++ object | Linked, inspected and ran each fixture. The native objects use Clang. |
| iOS ARM64 device and Intel and ARM64 simulators | Inspected the static archives, deployment commands and exported C function. No device run. |
| Android ARM64 API 21 | Linked with the local NDK r30. Inspected the shared library, imports and JNI export. No device run. |
| NetBSD x64 | Linked and inspected with an explicit Zig 0.17.1 linker. No runtime test. |
| Windows GNU and gnullvm x64 | Linked on macOS, inspected PE imports and ran both executables on Windows Server 2025. |
| Windows gnullvm ARM64 | Linked on macOS and inspected the PE machine and imports. No ARM64 runtime test. |
| Windows MSVC x64 | Linked, inspected and ran on Windows Server 2025. The Mac lacked the SDK for a cross-link. |
| Windows MSVC ARM64 | Type-checked on macOS. No link or runtime test. |
| FreeBSD x64 | Type-checked. The linker lacked the target libraries. |
| Cortex-M0 (`thumbv6m-none-eabi`) | Linked a firmware with `cortex-m-rt`, and one inside a host program. Inspected the machine, entry point and segments. No device run. |

## Build requirements

Linux GNU x64 and ARM64 accept glibc versions 2.17 through 2.44. A linker override conflicts with a version suffix.
The pure Rust fixture needs neither cross-GCC nor Docker. Native dependencies can require target headers, libraries and C or C++ tools.

- With managed Rust, Windows GNU uses the MinGW libraries from the selected Rust distribution.
  On Linux and macOS, crates such as `windows-sys` also need the `dlltool` of MinGW. Windows gnullvm does not need it.
- For Android ARM64, set `ANDROID_NDK_HOME` to the local NDK.
- For MSVC, supply `VCToolsInstallDir`, `WindowsSdkDir` and `WindowsSDKVersion`.

Subrosa does not download those SDKs or accept their licenses.
