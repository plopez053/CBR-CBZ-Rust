//! Recorre una carpeta de JPEG progresivos y dice, por archivo, si se rehacen exactos
//! (byte a byte) a partir de sus coeficientes o por qué no.
//!
//! ```sh
//! cargo run --release -p comic-archivo --example progresivos -- carpeta/
//! ```

// Se compilan los módulos del crate tal cual, porque no son públicos.
#![allow(dead_code)]
#[path = "../src/jpeg.rs"]
mod jpeg;
#[path = "../src/progresivo.rs"]
mod progresivo;

use progresivo::Progresivo;
use std::time::Instant;

fn main() {
    let carpeta = std::env::args().nth(1).expect("falta la carpeta");
    let mut rutas: Vec<_> = std::fs::read_dir(&carpeta)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
        })
        .collect();
    rutas.sort();

    let mut exactos = 0;
    for ruta in &rutas {
        let nombre = ruta.file_name().unwrap().to_string_lossy();
        let bytes = std::fs::read(ruta).unwrap();
        let t = Instant::now();
        match Progresivo::analizar(&bytes) {
            Ok(p) => {
                exactos += 1;
                let coeficientes: usize = p.componentes.iter().map(|c| c.coef.len()).sum();
                println!(
                    "{nombre}: exacto ({} bytes, esqueleto {}, {coeficientes} coeficientes, {:.0} ms)",
                    bytes.len(),
                    p.esqueleto().len(),
                    t.elapsed().as_secs_f64() * 1000.0
                );
            }
            Err(e) => println!("{nombre}: ERROR {e}"),
        }
    }
    println!("{exactos} de {} exactos", rutas.len());
}
