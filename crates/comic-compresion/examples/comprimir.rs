//! Comprime o descomprime cómics desde la terminal, sin abrir la app.
//!
//! ```sh
//! cargo run --release -p comic-compresion --example comprimir -- tomo1.cbz tomo2.cbr
//! cargo run --release -p comic-compresion --example comprimir -- --restaurar tomo1.cbz
//! cargo run --release -p comic-compresion --example comprimir -- --maxima tomo1.cbz
//! cargo run --release -p comic-compresion --example comprimir -- --hilos 4 carpeta/
//! ```
//! Con una carpeta, todos los cómics que haya dentro (y en sus subcarpetas).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() {
    let mut hilos = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut restaurar = false;
    let mut archivar = false;
    let mut rutas: Vec<PathBuf> = Vec::new();

    let mut argumentos = std::env::args().skip(1);
    while let Some(argumento) = argumentos.next() {
        match argumento.as_str() {
            "--restaurar" => restaurar = true,
            "--maxima" => archivar = true,
            "--hilos" => {
                hilos = argumentos
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or_else(|| {
                        eprintln!("--hilos necesita un número");
                        std::process::exit(2);
                    })
            }
            _ => rutas.push(PathBuf::from(argumento)),
        }
    }
    if rutas.is_empty() {
        eprintln!("Uso: comprimir [--restaurar | --maxima] [--hilos N] <cómic o carpeta>...");
        std::process::exit(2);
    }

    let mut comics = Vec::new();
    for ruta in rutas {
        recoger(&ruta, &mut comics);
    }

    let (mut antes, mut despues) = (0u64, 0u64);
    let sin_cancelar = AtomicBool::new(false);
    for ruta in &comics {
        let inicio = Instant::now();
        let avance = |hechas: usize, total: usize| {
            eprint!("\r{:<60} {hechas}/{total}", recortar(ruta));
        };
        let resultado = if restaurar {
            comic_compresion::descomprimir(ruta, hilos, &sin_cancelar, avance)
        } else if archivar {
            comic_compresion::archivar(ruta, hilos, &sin_cancelar, avance)
        } else {
            comic_compresion::comprimir(ruta, hilos, &sin_cancelar, avance)
        };
        match resultado {
            Ok(hecho) => {
                antes += hecho.antes;
                despues += hecho.despues;
                eprintln!(
                    "\r{:<60} {} MB -> {} MB ({} %) en {:.1} s",
                    recortar(ruta),
                    hecho.antes / 1_000_000,
                    hecho.despues / 1_000_000,
                    hecho.despues * 100 / hecho.antes.max(1),
                    inicio.elapsed().as_secs_f64(),
                );
            }
            Err(e) => eprintln!("\r{:<60} sin tocar: {e}", recortar(ruta)),
        }
    }
    if comics.len() > 1 {
        eprintln!(
            "Total: {} MB -> {} MB ({} %)",
            antes / 1_000_000,
            despues / 1_000_000,
            despues * 100 / antes.max(1)
        );
    }
}

fn recoger(ruta: &Path, comics: &mut Vec<PathBuf>) {
    if ruta.is_dir() {
        let Ok(entradas) = std::fs::read_dir(ruta) else {
            return;
        };
        let mut hijos: Vec<PathBuf> = entradas.flatten().map(|e| e.path()).collect();
        hijos.sort();
        for hijo in hijos {
            recoger(&hijo, comics);
        }
    } else if ruta.extension().is_some_and(|e| {
        ["cbz", "cbr", "cb7", "cbt"].contains(&e.to_string_lossy().to_lowercase().as_str())
    }) {
        comics.push(ruta.to_path_buf());
    }
}

fn recortar(ruta: &Path) -> String {
    let nombre = ruta.file_name().unwrap_or_default().to_string_lossy();
    nombre.chars().take(58).collect()
}
