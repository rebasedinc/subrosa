//! GNU response arguments round-trip every argument byte. A raw parse only removes input bytes.

#![no_main]

use subrosa::format::response;

fn run(data: &[u8]) {
    let wide: Vec<_> = data
        .chunks(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]))
        .collect();
    let windows: Vec<_> = wide.split(|&unit| unit == 0).collect();
    let mut quoted = Vec::new();
    for argument in &windows {
        quoted.extend(response::quote_windows(argument.iter().copied()));
        quoted.push(10);
    }
    assert_eq!(response::parse_windows(&quoted), windows);
    let _ = response::parse_windows(&wide);
    let arguments: Vec<&[u8]> = data.split(|byte| *byte == 0).collect();
    let mut encoded = Vec::new();
    for argument in &arguments {
        response::write(argument, &mut encoded).unwrap();
    }
    assert_eq!(response::parse(&encoded), arguments);
    let mut rest = data;
    for argument in response::parse(data) {
        for byte in argument {
            let at = rest
                .iter()
                .position(|given| *given == byte)
                .expect("a token only keeps input bytes");
            rest = &rest[at + 1..];
        }
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
