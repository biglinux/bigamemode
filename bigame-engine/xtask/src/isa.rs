//! Which x86-64 microarchitecture level a program's code needs.
//!
//! A report, not a verdict: a disassembly cannot tell an instruction used
//! only after a CPUID check (as in Rust's std and memchr) from one every
//! processor runs. `legacy-cpu` is the test. For a program built without such
//! checks, falcond for one, it shows the level it was built for.

use anyhow::{Context, ensure};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

const SSE3: &str = "addsubpd addsubps haddpd haddps hsubpd hsubps lddqu movddup movshdup \
    movsldup fisttp fisttps fisttpl fisttpll monitor mwait";
const SSSE3: &str = "pabsb pabsw pabsd palignr phaddw phaddd phaddsw phsubw phsubd phsubsw \
    pmaddubsw pmulhrsw pshufb psignb psignw psignd";
const SSE41: &str = "blendpd blendps blendvpd blendvps dppd dpps extractps insertps movntdqa \
    mpsadbw packusdw pblendvb pblendw pcmpeqq pextrb pextrd pextrq phminposuw pinsrb pinsrd \
    pinsrq pmaxsb pmaxsd pmaxud pmaxuw pminsb pminsd pminud pminuw pmovsxbd pmovsxbq pmovsxbw \
    pmovsxdq pmovsxwd pmovsxwq pmovzxbd pmovzxbq pmovzxbw pmovzxdq pmovzxwd pmovzxwq pmuldq \
    pmulld ptest roundpd roundps roundsd roundss";
const SSE42: &str = "pcmpestri pcmpestrm pcmpistri pcmpistrm pcmpgtq crc32 crc32b crc32w crc32l \
    crc32q";
const BMI1: &str = "andn bextr blsi blsmsk blsr";
const BMI2: &str = "bzhi mulx pdep pext rorx sarx shlx shrx";
/// Integer instructions that AVX2 added at any vector width.
const AVX2: [&str; 7] = [
    "vpbroadcast",
    "vpgather",
    "vgather",
    "vpmaskmov",
    "vpsllv",
    "vpsrlv",
    "vpsrav",
];

pub fn run(binary: &Path, max_level: Option<u8>) -> anyhow::Result<ExitCode> {
    let mut objdump = Command::new("objdump")
        .args(["-d", "--no-show-raw-insn"])
        .arg(binary)
        .stdout(Stdio::piped())
        .spawn()
        .context("objdump")?;
    let listing = objdump.stdout.take().context("objdump has no output")?;

    let mut total = 0;
    let mut found = BTreeMap::<(u8, &str), BTreeMap<String, usize>>::new();
    for line in BufReader::new(listing).lines() {
        let line = line?;
        let Some((mnemonic, operands)) = instruction(&line) else {
            continue;
        };
        total += 1;
        if let Some(extension) = classify(mnemonic, operands) {
            let names = found.entry(extension).or_default();
            *names.entry(mnemonic.to_owned()).or_default() += 1;
        }
    }
    ensure!(objdump.wait()?.success(), "objdump failed");

    let level = found.keys().map(|(level, _)| *level).max().unwrap_or(1);
    println!(
        "{}: {total} instructions, highest level x86-64-v{level}",
        binary.display()
    );
    for ((level, extension), names) in &found {
        let count: usize = names.values().sum();
        let mut common: Vec<_> = names.iter().collect();
        common.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let common: Vec<String> = common
            .iter()
            .take(5)
            .map(|(name, n)| format!("{name} {n}"))
            .collect();
        println!(
            "  v{level}  {extension:<10} {count:>6}  ({})",
            common.join(", ")
        );
    }
    if max_level.is_some_and(|max| level > max) {
        println!("FAIL: instructions above the level allowed");
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

/// The mnemonic, without prefixes, and operands of a line of objdump's
/// listing; `None` when it holds no instruction.
fn instruction(line: &str) -> Option<(&str, &str)> {
    let (address, mut rest) = line.trim_start().split_once(":\t")?;
    if !address.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    loop {
        let (word, operands) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let operands = operands.trim_start();
        let is_prefix = matches!(
            word,
            "lock" | "notrack" | "bnd" | "data16" | "addr32" | "cs" | "ds"
        ) || word.starts_with("rep");
        if !is_prefix || operands.is_empty() {
            return word
                .starts_with(|c: char| c.is_ascii_lowercase())
                .then_some((word, operands));
        }
        rest = operands;
    }
}

/// The level and extension that introduced an instruction; `None` for the
/// baseline.
fn classify(mnemonic: &str, operands: &str) -> Option<(u8, &'static str)> {
    // objdump's size suffixes (popcntq, shlxq): the name with and without.
    let bare = mnemonic
        .strip_suffix(['b', 'w', 'l', 'q'])
        .unwrap_or(mnemonic);
    let is_one_of = |names: &str| {
        names
            .split_ascii_whitespace()
            .any(|n| n == mnemonic || n == bare)
    };
    let uses_mask = operands
        .split("%k")
        .skip(1)
        .any(|after| after.starts_with(|c: char| ('0'..='7').contains(&c)));
    if operands.contains("zmm") || uses_mask {
        return Some((4, "AVX-512"));
    }
    // Encoded as REP BSF, which a processor without BMI1 runs as BSF: the
    // same result for the non-zero inputs LLVM emits it for.
    if is_one_of("tzcnt") {
        return Some((1, "TZCNT (runs as BSF before BMI1)"));
    }
    for (names, extension) in [
        (BMI2, "BMI2"),
        (BMI1, "BMI1"),
        ("lzcnt", "LZCNT"),
        ("movbe", "MOVBE"),
        ("vcvtph2ps vcvtps2ph", "F16C"),
    ] {
        if is_one_of(names) {
            return Some((3, extension));
        }
    }
    if ["vfmadd", "vfmsub", "vfnmadd", "vfnmsub"]
        .iter()
        .any(|p| mnemonic.starts_with(p))
    {
        return Some((3, "FMA"));
    }
    if mnemonic.starts_with('v') && !matches!(mnemonic, "verr" | "verw") {
        let is_integer =
            mnemonic.starts_with("vp") || matches!(mnemonic, "vinserti128" | "vextracti128");
        let is_avx2 = (is_integer && operands.contains("ymm"))
            || AVX2.iter().any(|p| mnemonic.starts_with(p));
        return Some((3, if is_avx2 { "AVX2" } else { "AVX" }));
    }
    [
        ("popcnt", "POPCNT"),
        ("cmpxchg16b", "CMPXCHG16B"),
        (SSE42, "SSE4.2"),
        (SSE41, "SSE4.1"),
        (SSSE3, "SSSE3"),
        (SSE3, "SSE3"),
    ]
    .into_iter()
    .find(|(names, _)| is_one_of(names))
    .map(|(_, extension)| (2, extension))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instruction_raises_the_level_that_introduced_it() {
        for (line, expected) in [
            ("  401000:\tmov    %rax,%rbx", None),
            ("  401000:\tlock cmpxchg16b (%rdi)", Some((2, "CMPXCHG16B"))),
            ("  401000:\tpopcntq %rax,%rbx", Some((2, "POPCNT"))),
            ("  401000:\trep stos %al,%es:(%rdi)", None),
            (
                "  401000:\ttzcnt  %rax,%rbx",
                Some((1, "TZCNT (runs as BSF before BMI1)")),
            ),
            ("  401000:\tshlx   %rcx,%rax,%rax", Some((3, "BMI2"))),
            ("  401000:\tvmovaps %ymm0,%ymm1", Some((3, "AVX"))),
            ("  401000:\tvpaddd %ymm0,%ymm1,%ymm2", Some((3, "AVX2"))),
            (
                "  401000:\tvpaddd %xmm0,%xmm1,%xmm2{%k1}",
                Some((4, "AVX-512")),
            ),
        ] {
            let (mnemonic, operands) = instruction(line).unwrap();
            assert_eq!(classify(mnemonic, operands), expected, "{line}");
        }
        assert_eq!(instruction("0000000000401000 <main>:"), None);
        assert_eq!(instruction("  401000:\t(bad)"), None);
    }
}
