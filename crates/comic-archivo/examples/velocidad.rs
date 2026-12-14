//! Mide la velocidad del compresor como lo usa la app: cada página por separado y varias
//! a la vez, una por hilo. Repite la medida varias veces y da la mejor y la peor.
//! Imprime también una huella de todo lo comprimido: si un cambio solo debía acelerar,
//! la huella tiene que salir igual que antes.
//!
//! ```sh
//! cargo run --release -p comic-archivo --example velocidad -- carpeta/ [--hilos N] [--vueltas N]
//! ```

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Reparte `n` trabajos entre `hilos` hilos y devuelve los resultados en orden.
fn en_paralelo<T: Send>(n: usize, hilos: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let siguiente = AtomicUsize::new(0);
    let resultados: Mutex<Vec<Option<T>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..hilos {
            s.spawn(|| loop {
                let i = siguiente.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let r = f(i);
                resultados.lock().unwrap()[i] = Some(r);
            });
        }
    });
    resultados
        .into_inner()
        .unwrap()
        .into_iter()
        .map(Option::unwrap)
        .collect()
}

/// FNV-1a de 64 bits: basta para ver si dos salidas son iguales.
fn huella(trozos: &[Vec<u8>]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for t in trozos {
        for &b in t.iter().chain(&(t.len() as u64).to_le_bytes()) {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn main() {
    let mut argumentos = std::env::args().skip(1);
    let carpeta = argumentos.next().expect("falta la carpeta");
    let mut hilos =
        std::thread::available_parallelism().map_or(4, |n| n.get().saturating_sub(1).max(1));
    let mut vueltas = 3;
    while let Some(a) = argumentos.next() {
        match a.as_str() {
            "--hilos" => {
                hilos = argumentos
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--hilos N")
            }
            "--vueltas" => {
                vueltas = argumentos
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--vueltas N")
            }
            otro => panic!("opción desconocida: {otro}"),
        }
    }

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
    let paginas: Vec<Vec<u8>> = rutas.iter().map(|r| std::fs::read(r).unwrap()).collect();
    let total: usize = paginas.iter().map(|p| p.len()).sum();
    let n = paginas.len();
    println!(
        "{n} páginas, {:.1} MB, {hilos} hilos, {vueltas} vueltas",
        total as f64 / 1e6
    );

    let (mut comprimir, mut descomprimir) = (Vec::new(), Vec::new());
    let mut salida = Vec::new();
    for _ in 0..vueltas {
        let inicio = Instant::now();
        salida = en_paralelo(n, hilos, |i| {
            comic_archivo::comprimir_pagina(&paginas[i]).expect("página que no se puede archivar")
        });
        comprimir.push(inicio.elapsed().as_secs_f64());
        let inicio = Instant::now();
        let vuelta = en_paralelo(n, hilos, |i| {
            comic_archivo::descomprimir_pagina(&salida[i]).unwrap()
        });
        descomprimir.push(inicio.elapsed().as_secs_f64());
        assert!(vuelta == paginas, "alguna página no vuelve exacta");
    }
    let tam: usize = salida.iter().map(|s| s.len()).sum();
    let rango = |v: &[f64]| {
        let min = v.iter().cloned().fold(f64::MAX, f64::min);
        let max = v.iter().cloned().fold(0.0, f64::max);
        (min, max)
    };
    let (cmin, cmax) = rango(&comprimir);
    let (dmin, dmax) = rango(&descomprimir);
    println!(
        "Tamaño {:.2} % del JPEG, huella {:016x}",
        tam as f64 * 100.0 / total as f64,
        huella(&salida)
    );
    println!(
        "Comprimir: {:.1}-{:.1} s en total, {:.2} s por página y hilo",
        cmin,
        cmax,
        cmin * hilos as f64 / n as f64
    );
    println!(
        "Descomprimir: {:.1}-{:.1} s en total, {:.2} s por página y hilo",
        dmin,
        dmax,
        dmin * hilos as f64 / n as f64
    );
}
