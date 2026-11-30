//! Mide cuánto tarda en decodificarse una página de un cómic (comprimido o no).
//! Uso: cargo run --release -p comic-compresion --example velocidad -- tomo.cbz

use std::time::Instant;

fn main() {
    let ruta = std::env::args().nth(1).expect("falta la ruta del cómic");
    let mut comic = comic_core::Comic::abrir(&ruta).expect("no se pudo abrir");
    let total = comic.paginas().len();
    let paso = (total / 20).max(1);
    let (mut leer, mut decodificar, mut n) = (0.0, 0.0, 0);
    for i in (0..total).step_by(paso) {
        let t = Instant::now();
        let bytes = comic.leer(i).unwrap();
        leer += t.elapsed().as_secs_f64();
        let t = Instant::now();
        let imagen = comic_imagen::decodificar(&bytes).unwrap();
        decodificar += t.elapsed().as_secs_f64();
        assert!(imagen.ancho > 0);
        n += 1;
    }
    println!(
        "{} ({:?}): leer {:.1} ms, decodificar {:.0} ms por página ({n} páginas)",
        ruta,
        comic.compresion(),
        leer / n as f64 * 1000.0,
        decodificar / n as f64 * 1000.0
    );
}
