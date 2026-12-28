fn main() {
    println!("the runtime has {} bytes", small_runtime::WASM_BINARY.unwrap().len());
}
