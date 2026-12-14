// Embeds the OAuth client masked with a per-build keystream, so it is not a plain string in the binary.
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::{env, fs, path::Path};

const VARS: [(&str, &str); 2] = [("ALPTRA_GOOGLE_CLIENT_ID", "CLIENT_ID"), ("ALPTRA_GOOGLE_CLIENT_SECRET", "CLIENT_SECRET")];

fn keystream(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        })
        .collect()
}

fn main() {
    let mut out = String::new();
    for (var, name) in VARS {
        println!("cargo:rerun-if-env-changed={var}");
        let value = env::var(var).unwrap_or_default();
        let seed = RandomState::new().hash_one(var);
        let masked: Vec<u8> = value.bytes().zip(keystream(seed, value.len())).map(|(b, k)| b ^ k).collect();
        out.push_str(&format!("const {name}_SEED: u64 = {seed:#x};\nconst {name}_DATA: &[u8] = &{masked:?};\n"));
    }
    let path = Path::new(&env::var("OUT_DIR").unwrap()).join("oauth_client.rs");
    fs::write(path, out).unwrap();
}
