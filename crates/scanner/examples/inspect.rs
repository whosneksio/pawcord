//! Looks at a Phoenix without starting it: does it still import what pawcord replaces, and how long does
//! a search of it take?
//!
//! `cargo run --release -p pawcord-scanner --example inspect -- <Discord.exe>`

use std::time::Instant;

use pawcord_scanner::{PeImage, Scanner};

const IMPORTS: [(&str, &str); 5] = [
    ("crypt32.dll", "CertGetCertificateChain"),
    ("crypt32.dll", "CertVerifyCertificateChainPolicy"),
    ("ws2_32.dll", "connect"),
    ("ws2_32.dll", "getaddrinfo"),
    ("kernel32.dll", "CreateProcessW"),
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = std::env::args_os().nth(1).ok_or("which file?")?;
    let image = PeImage::from_file(&std::fs::read(file)?)?;
    println!(
        "build {:016x}, {} functions",
        image.build_id().0,
        image.function_count()
    );
    for (dll, symbol) in IMPORTS {
        println!(
            "{symbol}: {}",
            if image.import_slot(dll, symbol).is_some() {
                "ok"
            } else {
                "MISSING"
            }
        );
    }
    let scanner = Scanner::new(&image);
    let function = image
        .fragments()
        .nth(image.function_count() / 2)
        .ok_or("no functions")?;
    let start = Instant::now();
    let users = scanner.xrefs_to(function.start)?.len();
    println!(
        "{users} users of {:?} in {:?}",
        function.start,
        start.elapsed()
    );
    let print = scanner.fingerprint(function)?;
    let start = Instant::now();
    println!(
        "fingerprint search: {:?} in {:?}",
        scanner.find_fingerprint(print),
        start.elapsed()
    );
    Ok(())
}
