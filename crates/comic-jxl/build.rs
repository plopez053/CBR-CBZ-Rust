//! Compila libjxl (C++) con cmake y el puente en C que lo envuelve, y los enlaza
//! estáticamente. La primera vez tarda unos minutos; después queda en caché en
//! `target/` hasta que cambie este archivo.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/puente.c");
    println!("cargo:rerun-if-env-changed=COMIC_JXL_FUENTE");

    let fuente = fuente_de_libjxl();
    let instalado = compilar_libjxl(&fuente);
    compilar_puente(&instalado);
    enlazar(&instalado);
}

/// Dónde está el código fuente de libjxl: la variable `COMIC_JXL_FUENTE` o, si no, la
/// copia que trae el crate `jpegxl-src`, cuya carpeta se pregunta a cargo.
fn fuente_de_libjxl() -> PathBuf {
    if let Some(ruta) = env::var_os("COMIC_JXL_FUENTE") {
        return PathBuf::from(ruta);
    }

    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let salida = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--offline"])
        .env_remove("RUSTFLAGS")
        .output()
        .expect("no se pudo ejecutar `cargo metadata`");
    assert!(
        salida.status.success(),
        "`cargo metadata` ha fallado: {}",
        String::from_utf8_lossy(&salida.stderr)
    );
    let json = String::from_utf8_lossy(&salida.stdout);

    // Sin analizar el JSON entero: el manifiesto del paquete `jpegxl-src` es el campo
    // `manifest_path` que sigue a su `name` (con `version` detrás: así no se confunde
    // con la mención del paquete en la lista de dependencias de este crate).
    let marca = "\"name\":\"jpegxl-src\",\"version\":";
    let desde = json
        .find(marca)
        .expect("el crate jpegxl-src no está entre las dependencias");
    let resto = &json[desde..];
    let clave = "\"manifest_path\":\"";
    let inicio = resto
        .find(clave)
        .expect("`cargo metadata` no dice dónde está jpegxl-src")
        + clave.len();
    let fin = resto[inicio..].find('"').expect("manifiesto sin cerrar");
    // Las barras invertidas de Windows van escapadas en el JSON.
    let manifiesto = resto[inicio..inicio + fin].replace("\\\\", "\\");

    Path::new(&manifiesto)
        .parent()
        .expect("manifiesto sin carpeta")
        .join("libjxl")
}

/// Compila e instala libjxl en `OUT_DIR`. Siempre optimizado: sin optimizar,
/// decodificar una página tardaría segundos.
fn compilar_libjxl(fuente: &Path) -> PathBuf {
    assert!(
        fuente.join("CMakeLists.txt").exists(),
        "no se encuentra el código de libjxl en {}",
        fuente.display()
    );

    let mut config = cmake::Config::new(fuente);
    config
        .profile("Release")
        .define("BUILD_TESTING", "OFF")
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("JPEGXL_ENABLE_TOOLS", "OFF")
        .define("JPEGXL_ENABLE_DOXYGEN", "OFF")
        .define("JPEGXL_ENABLE_MANPAGES", "OFF")
        .define("JPEGXL_ENABLE_BENCHMARK", "OFF")
        .define("JPEGXL_ENABLE_EXAMPLES", "OFF")
        .define("JPEGXL_ENABLE_JNI", "OFF")
        .define("JPEGXL_ENABLE_SJPEG", "OFF")
        .define("JPEGXL_ENABLE_OPENEXR", "OFF")
        .define("JPEGXL_ENABLE_JPEGLI", "OFF")
        .define("JPEGXL_ENABLE_PLUGINS", "OFF")
        .define("JPEGXL_ENABLE_DEVTOOLS", "OFF")
        .define("JPEGXL_ENABLE_FUZZERS", "OFF")
        .define("JPEGXL_BUNDLE_LIBPNG", "OFF")
        .define("JPEGXL_ENABLE_SKCMS", "ON")
        .define("JPEGXL_ENABLE_TRANSCODE_JPEG", "ON")
        .define("JPEGXL_ENABLE_BOXES", "ON")
        // Las pruebas de highway tardan y no hacen falta.
        .define("HWY_ENABLE_TESTS", "OFF")
        .define("HWY_ENABLE_EXAMPLES", "OFF")
        .define("HWY_ENABLE_CONTRIB", "OFF");

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // El mismo runtime de C que usa Rust: dinámico salvo que se pida `crt-static`.
        let estatico = env::var("CARGO_CFG_TARGET_FEATURE")
            .map(|f| f.split(',').any(|f| f == "crt-static"))
            .unwrap_or(false);
        config.define(
            "CMAKE_MSVC_RUNTIME_LIBRARY",
            if estatico {
                "MultiThreaded"
            } else {
                "MultiThreadedDLL"
            },
        );
    }

    if let Ok(hilos) = std::thread::available_parallelism() {
        config.env("CMAKE_BUILD_PARALLEL_LEVEL", hilos.to_string());
    }

    config.build()
}

/// El puente en C (`src/puente.c`): funciones sencillas sobre la API de libjxl, para no
/// tener que copiar sus estructuras a Rust.
fn compilar_puente(instalado: &Path) {
    cc::Build::new()
        .file("src/puente.c")
        .include(instalado.join("include"))
        // Las cabeceras de libjxl marcan las funciones como importadas de una DLL si
        // no se les dice que el enlace es estático.
        .define("JXL_STATIC_DEFINE", None)
        .opt_level(2)
        .warnings(true)
        .compile("comic_jxl_puente");
}

fn enlazar(instalado: &Path) {
    for carpeta in ["lib", "lib64"] {
        let ruta = instalado.join(carpeta);
        if ruta.exists() {
            println!("cargo:rustc-link-search=native={}", ruta.display());
        }
    }
    // El orden importa en Linux: cada librería antes de las que necesita.
    for lib in [
        "jxl",
        "jxl_cms",
        "hwy",
        "brotlienc",
        "brotlidec",
        "brotlicommon",
    ] {
        println!("cargo:rustc-link-lib=static={lib}");
    }

    let sistema = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let entorno = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if sistema == "linux" || (sistema == "windows" && entorno == "gnu") {
        println!("cargo:rustc-link-lib=stdc++");
    } else if sistema == "macos" || sistema == "freebsd" {
        println!("cargo:rustc-link-lib=c++");
    }
}
