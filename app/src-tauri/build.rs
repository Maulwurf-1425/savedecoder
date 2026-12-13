fn main() {
    // Die Versionsnummer setzt der GitHub-Build (z. B. 0.1.42); lokal heißt sie „dev“.
    println!("cargo:rerun-if-env-changed=SAVEDECODER_VERSION");
    tauri_build::build()
}
