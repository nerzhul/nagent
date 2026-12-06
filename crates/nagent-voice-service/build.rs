//! Build script for `nagent-voice-service`.
//!
//! Re-emits `cargo:rustc-link-lib` directives for `sonic` and
//! `pcaudio` (the Piper TTS engine is always compiled, plan
//! 1791998742957 — no `tts` cargo feature anymore). This works
//! around two upstream packaging bugs in `espeak-rs-sys` 0.2.0
//! (auto-detected but never relayed by its build script):
//! - espeak-ng's `wavegen.o` references `sonicCreateStream` etc.
//!   (libsonic) but the link directive is dropped.
//! - espeak-ng's `speech.c` references `audio_object_open` etc.
//!   (libpcaudio) — same.
//!
//! (Moved here from `nagent-server/build.rs` with the voice split,
//! plan 1791998742957: the main server no longer links the TTS engine.)
//!
//! All three libs ship as system packages on every distro we care
//! about. Linking dynamically is preferred for the smaller binary.

fn main() {
    println!("cargo:rerun-if-env-changed=SONIC_LINK_KIND");
    println!("cargo:rerun-if-env-changed=PCAUDIO_LINK_KIND");
    // Default to dynamic linking against the system libs.
    // Operators who need static links (rare; usually for embedded
    // deployments) can override with `*_LINK_KIND=static`.
    let sonic_kind = std::env::var("SONIC_LINK_KIND").unwrap_or_else(|_| "dylib".into());
    let pcaudio_kind = std::env::var("PCAUDIO_LINK_KIND").unwrap_or_else(|_| "dylib".into());
    println!("cargo:rustc-link-lib={sonic_kind}=sonic");
    println!("cargo:rustc-link-lib={pcaudio_kind}=pcaudio");
    println!("cargo:rerun-if-changed=build.rs");
}
