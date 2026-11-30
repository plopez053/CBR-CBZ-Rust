//! Mide el compresor de archivo con una carpeta de páginas JPEG: tamaño, tiempo y si
//! todas vuelven exactas. Con `--sueltas`, además, cada página por separado (sin que el
//! modelo aprenda de las anteriores), para ver cuánto aporta aprender del tomo.
//!
//! ```sh
//! cargo run --release -p comic-archivo --example probar -- carpeta/ [--sueltas]
//! ```
//!
//! Con `--features medir` imprime además en qué se van los bits (recuento de no ceros,
//! AC cero/exponente/signo/mantisa, DC) y cuánto cuesta cada decisión.

use std::time::Instant;

fn main() {
    let mut argumentos = std::env::args().skip(1);
    let carpeta = argumentos.next().expect("falta la carpeta");
    let sueltas = argumentos.any(|a| a == "--sueltas");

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
    let referencias: Vec<&[u8]> = paginas.iter().map(|p| p.as_slice()).collect();
    let total: usize = paginas.iter().map(|p| p.len()).sum();
    println!("{} páginas, {:.1} MB", paginas.len(), total as f64 / 1e6);

    let inicio = Instant::now();
    let (archivo, informe) = comic_archivo::comprimir(&referencias);
    let t_comprimir = inicio.elapsed().as_secs_f64();
    let inicio = Instant::now();
    let vuelta = comic_archivo::descomprimir(&archivo).expect("no se pudo descomprimir");
    let t_descomprimir = inicio.elapsed().as_secs_f64();
    let exactas = vuelta.iter().zip(&paginas).filter(|(a, b)| a == b).count();
    println!(
        "Tomo seguido: {:.2} % del JPEG ({:.1} MB), comprimir {:.2} s/página, descomprimir {:.2} s/página, \
         exactas {}/{}, en bruto {}",
        archivo.len() as f64 * 100.0 / total as f64,
        archivo.len() as f64 / 1e6,
        t_comprimir / paginas.len() as f64,
        t_descomprimir / paginas.len() as f64,
        exactas,
        paginas.len(),
        informe.en_bruto,
    );

    if sueltas {
        let suma: usize = referencias
            .iter()
            .map(|p| comic_archivo::comprimir(&[p]).0.len())
            .sum();
        println!(
            "Página a página: {:.2} % del JPEG",
            suma as f64 * 100.0 / total as f64
        );
    }
}
