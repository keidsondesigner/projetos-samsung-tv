fn main() {
    // Garante que trocar os ícones recompila o recurso do .exe (inclusive com cache do Actions)
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build()
}
