#[cfg(feature = "std")]
fn main() {
    substrate_wasm_builder::WasmBuilder::new()
        .with_current_project()
        .export_heap_base()
        .import_memory()
        .disable_runtime_version_section_check()
        .build();
}

#[cfg(not(feature = "std"))]
fn main() {}
