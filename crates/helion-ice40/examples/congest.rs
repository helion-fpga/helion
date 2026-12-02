//! Route the congested design of `helion-targets/tests/family_congestion.rs`
//! (n registers, each a function of five others across the register file)
//! on the HX8K and print a hash of the `.asc`.
//!
//! ```text
//! cargo run --release -p helion-ice40 --example congest -- 600
//! ```

#[path = "../tests/common/congest.rs"]
mod congest;

use helion_backend::Backend;
use helion_ice40::Ice40Backend;
use std::hash::{Hash, Hasher};
use std::time::Instant;

fn main() {
    let n: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(600);
    let d = congest::congested_design(n);
    let b = Ice40Backend::new("ice40-hx8k");
    let t = Instant::now();
    let packed = b.pack(&d).expect("pack");
    let placed = b.place(&packed).expect("place");
    eprintln!("congest {n}: {} LUT4, {} FF, placed in {:.1} s", packed.luts.len(), packed.ffs.len(), t.elapsed().as_secs_f64());
    let t = Instant::now();
    match b.route(&placed) {
        Ok(routed) => {
            let asc = b.bitstream(&routed).expect("bitstream");
            let mut h = std::hash::DefaultHasher::new();
            asc.hash(&mut h);
            eprintln!("congest {n}: routed in {:.1} s", t.elapsed().as_secs_f64());
            println!("asc {:016x} {} bytes", h.finish(), asc.len());
        }
        Err(e) => {
            eprintln!("congest {n}: route failed after {:.1} s: {e}", t.elapsed().as_secs_f64());
            std::process::exit(1);
        }
    }
}
