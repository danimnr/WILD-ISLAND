fn main() {
    // Cambiar un icono debe volver a incrustarlo en el .exe y en el icono de la bandeja.
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build();
}
