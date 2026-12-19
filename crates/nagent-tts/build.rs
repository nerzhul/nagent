//! Build script — re-emits `cargo:rustc-link-lib` directives for
//! `sonic` and `pcaudio` when an espeak-ng-backed engine feature is
//! on (plan 1797500000003, Kokoro TTS).
//!
//! Same workaround as `nagent-voice-service/build.rs` for the same
//! two upstream packaging bugs in `espeak-rs-sys` 0.2.0 (auto-detected
//! but never relayed by its build script): espeak-ng's `wavegen.o`
//! references libsonic symbols and `speech.c` references libpcaudio
//! symbols, but the CMake link directives are dropped when the
//! archives are consumed outside the CMake target graph. This crate's
//! OWN test binaries link the synthesizer directly, so the directives
//! must be re-emitted here as well (the voice-service build script
//! only covers that binary).
//!
//! `SONIC_LINK_KIND` / `PCAUDIO_LINK_KIND` override the link kind
//! (`dylib` default, `static` for fully static links) — same contract
//! as the voice-service build script.

fn main() {
    // `CARGO_FEATURE_*` env vars are set by cargo for every enabled
    // feature of THIS crate at build-script time.
    let espeak_in_graph = std::env::var_os("CARGO_FEATURE_TTS").is_some()
        || std::env::var_os("CARGO_FEATURE_KOKORO").is_some();
    if espeak_in_graph {
        println!("cargo:rerun-if-env-changed=SONIC_LINK_KIND");
        println!("cargo:rerun-if-env-changed=PCAUDIO_LINK_KIND");
        let sonic_kind = std::env::var("SONIC_LINK_KIND").unwrap_or_else(|_| "dylib".into());
        let pcaudio_kind = std::env::var("PCAUDIO_LINK_KIND").unwrap_or_else(|_| "dylib".into());
        println!("cargo:rustc-link-lib={sonic_kind}=sonic");
        println!("cargo:rustc-link-lib={pcaudio_kind}=pcaudio");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
