/// Pinyin initials for filename search: the first byte of each character's
/// primary plain reading, as runs of consecutive code points. This replaces the
/// full reading tables in the executable with about 40 KB of initials.
fn pinyin_initials() {
    use pinyin::ToPinyin;
    let mut runs: Vec<(u32, u32, u32)> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    for code in 0..=0x10FFFFu32 {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        let Some(reading) = ch.to_pinyin() else {
            continue;
        };
        let initial = reading.plain().as_bytes()[0];
        match runs.last_mut() {
            Some((start, len, _)) if *start + *len == code => *len += 1,
            _ => runs.push((code, 1, bytes.len() as u32)),
        }
        bytes.push(initial);
    }
    let mut output = String::from("pub(crate) static PINYIN_RUNS:&[(u32,u32,u32)]=&[");
    for (start, len, offset) in &runs {
        output.push_str(&format!("({start},{len},{offset}),"));
    }
    output.push_str(
        "];
",
    );
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out.join("pinyin_runs.rs"), output).expect("pinyin runs");
    std::fs::write(out.join("pinyin_initials.bin"), bytes).expect("pinyin initials");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    pinyin_initials();
}
