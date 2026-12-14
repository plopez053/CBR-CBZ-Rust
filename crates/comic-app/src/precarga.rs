//! Hilos en segundo plano que leen, decodifican y encogen páginas sin congelar la ventana.

use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use comic_core::Comic;
use comic_imagen::{Encogedor, Imagen};
use eframe::egui;

/// Cuántas páginas preparamos por detrás y por delante de la actual.
pub const ATRAS: usize = 1;
pub const DELANTE: usize = 2;

/// Ancho y alto en píxeles.
pub type Tamano = [u32; 2];

/// Lado máximo de una textura que aceptan casi todas las GPU (límite por defecto de wgpu).
const MAX_LADO_TEXTURA: u32 = 8192;

/// Tamaño más grande con el que la página cabe en `caja` sin deformarse.
/// Puede salir mayor que el original: es el tamaño con el que se verá en pantalla.
pub fn encajar([ancho, alto]: Tamano, [caja_ancho, caja_alto]: Tamano) -> Tamano {
    let escala = (caja_ancho as f64 / ancho as f64).min(caja_alto as f64 / alto as f64);
    let ajustar = |lado: u32| ((lado as f64 * escala).round() as u32).max(1);
    [ajustar(ancho), ajustar(alto)]
}

/// Tamaño de la textura que preparan los hilos para esa caja. Igual que [`encajar`],
/// pero nunca mayor que el original (agrandar no añade detalle; eso lo hace la GPU al
/// dibujar) ni que lo que admite la GPU.
pub fn tamano_textura(original: Tamano, caja: Tamano) -> Tamano {
    let [ancho, alto] = encajar(original, caja);
    let tamano = [ancho.min(original[0]), alto.min(original[1])];
    if tamano[0] > MAX_LADO_TEXTURA || tamano[1] > MAX_LADO_TEXTURA {
        encajar(tamano, [MAX_LADO_TEXTURA, MAX_LADO_TEXTURA])
    } else {
        tamano
    }
}

/// Los píxeles de `imagen` como imagen de egui, lista para subir a la GPU.
pub fn color_image(imagen: &Imagen) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied(
        [imagen.ancho as usize, imagen.alto as usize],
        &imagen.rgba,
    )
}

/// Encoge `original` al tamaño de textura para `caja` y la deja lista para la GPU.
pub fn encoger_para_caja(
    original: Imagen,
    caja: Tamano,
    encogedor: &mut Encogedor,
) -> Result<egui::ColorImage, String> {
    let [ancho, alto] = tamano_textura([original.ancho, original.alto], caja);
    Ok(color_image(&encogedor.encoger(original, ancho, alto)?))
}

/// Rango de páginas que queremos tener preparadas alrededor de `actual`.
/// La usan tanto la ventana como los hilos, para que ambos estén de acuerdo.
pub fn ventana(actual: usize, total: usize) -> RangeInclusive<usize> {
    let desde = actual.saturating_sub(ATRAS);
    let hasta = (actual + DELANTE).min(total.saturating_sub(1));
    desde..=hasta
}

/// Una página que pedimos y el hueco en el que tiene que caber.
#[derive(Clone, Copy)]
struct Peticion {
    indice: usize,
    caja: Tamano,
    /// Buscar también sus recuadros, para leerla por viñetas.
    vinetas: bool,
}

/// Una página ya preparada para subir a la GPU.
pub struct Pagina {
    pub indice: usize,
    /// Caja con la que se pidió.
    pub caja: Tamano,
    /// Tamaño de la imagen tal como viene en el archivo.
    pub original: Tamano,
    pub imagen: egui::ColorImage,
    /// Sus recuadros en orden de lectura, si se pidieron: en fracciones de la página (de 0
    /// a 1). Vacío si no se encontró ninguno; entonces se lee la página entera.
    pub recuadros: Option<Vec<egui::Rect>>,
}

/// Lo que contesta un hilo por cada página que se le pidió.
/// Llevan la caja con la que se pidió, para saber si sigue valiendo.
pub enum Respuesta {
    Lista(Pagina),
    Error(usize, String),
    /// Cuando le tocó, ya no hacía falta (página lejos o ventana redimensionada).
    Descartada(usize, Tamano),
}

/// Lo que se está viendo ahora mismo. Los hilos lo consultan para saltarse
/// las peticiones que se han quedado viejas mientras esperaban en la cola.
#[derive(Default)]
struct Estado {
    actual: AtomicUsize,
    /// La caja empaquetada en un solo número (ancho arriba, alto abajo) para poder
    /// leerla y escribirla de golpe sin `Mutex`.
    caja: AtomicU64,
}

fn empaquetar([ancho, alto]: Tamano) -> u64 {
    (u64::from(ancho) << 32) | u64::from(alto)
}

/// Comunicación con los hilos trabajadores: les pedimos páginas por un canal y
/// nos devuelven las imágenes por otro.
pub struct Precargador {
    peticiones: Sender<Peticion>,
    resultados: Receiver<Respuesta>,
    estado: Arc<Estado>,
}

impl Precargador {
    /// Arranca `hilos` trabajadores. El primero se queda con el `Comic` ya abierto;
    /// el resto abre el suyo desde `ruta`, porque leer del archivo necesita `&mut` y
    /// así cada hilo lee a su ritmo sin esperar a los demás.
    pub fn nuevo(comic: Comic, ruta: &Path, hilos: usize, ctx: egui::Context) -> Precargador {
        let (enviar_peticion, recibir_peticion) = mpsc::channel::<Peticion>();
        let (enviar_resultado, recibir_resultado) = mpsc::channel::<Respuesta>();
        let estado = Arc::new(Estado::default());

        // Un `Receiver` no se puede clonar: los hilos lo comparten tras un `Mutex`
        // y cada petición la coge el primero que esté libre.
        let recibir_peticion = Arc::new(Mutex::new(recibir_peticion));

        let mut primero = Some(comic);
        for _ in 0..hilos.max(1) {
            let comic = match primero.take() {
                Some(comic) => comic,
                None => match Comic::abrir(ruta) {
                    Ok(comic) => comic,
                    // Si no se puede reabrir, nos apañamos con los hilos que ya hay.
                    Err(_) => break,
                },
            };

            let trabajador = Trabajador {
                comic,
                peticiones: Arc::clone(&recibir_peticion),
                resultados: enviar_resultado.clone(),
                estado: Arc::clone(&estado),
                ctx: ctx.clone(),
            };
            thread::spawn(move || trabajador.trabajar());
        }

        Precargador {
            peticiones: enviar_peticion,
            resultados: recibir_resultado,
            estado,
        }
    }

    /// Avisa a los hilos de qué página se está viendo y de qué tamaño es el hueco.
    pub fn mover_a(&self, actual: usize, caja: Tamano) {
        self.estado.actual.store(actual, Ordering::Relaxed);
        self.estado.caja.store(empaquetar(caja), Ordering::Relaxed);
    }

    /// Pide una página encogida para caber en `caja` y, con `vinetas`, sus recuadros.
    /// No espera: la respuesta llega más tarde.
    pub fn pedir(&self, indice: usize, caja: Tamano, vinetas: bool) {
        let _ = self.peticiones.send(Peticion {
            indice,
            caja,
            vinetas,
        });
    }

    /// Recoge las respuestas que ya hayan llegado, sin bloquear.
    pub fn listas(&self) -> impl Iterator<Item = Respuesta> + '_ {
        self.resultados.try_iter()
    }
}

/// Lo que necesita cada hilo para trabajar por su cuenta.
struct Trabajador {
    comic: Comic,
    peticiones: Arc<Mutex<Receiver<Peticion>>>,
    resultados: Sender<Respuesta>,
    estado: Arc<Estado>,
    ctx: egui::Context,
}

impl Trabajador {
    /// Bucle del hilo. Termina cuando la ventana se cierra y se suelta el `Sender`.
    fn trabajar(mut self) {
        let total = self.comic.paginas().len();
        let id_hilo = thread::current().id();
        // Uno por hilo, para todas sus páginas: así reutiliza sus búferes.
        let mut encogedor = Encogedor::default();

        loop {
            // El candado se suelta al acabar esta línea: mientras decodificamos,
            // los demás hilos pueden ir cogiendo peticiones.
            let peticion = self.peticiones.lock().unwrap().recv();
            let Ok(Peticion {
                indice,
                caja,
                vinetas,
            }) = peticion
            else {
                break;
            };

            // Si el usuario ha saltado lejos o ha cambiado el tamaño de la ventana mientras
            // la petición esperaba en la cola, no gastamos tiempo en algo que se tiraría.
            let actual = self.estado.actual.load(Ordering::Relaxed);
            let caja_actual = self.estado.caja.load(Ordering::Relaxed);
            let lejos = !ventana(actual, total).contains(&indice);
            let redimensionada = empaquetar(caja) != caja_actual;
            let respuesta = if lejos || redimensionada {
                let motivo = if lejos {
                    "queda lejos"
                } else {
                    "cambió el tamaño de la vista"
                };
                eprintln!("[{id_hilo:?}] Página {indice} descartada ({motivo})");
                Respuesta::Descartada(indice, caja)
            } else {
                match self.preparar(indice, caja, vinetas, &mut encogedor) {
                    Ok((original, imagen, recuadros)) => Respuesta::Lista(Pagina {
                        indice,
                        caja,
                        original,
                        imagen,
                        recuadros,
                    }),
                    Err(e) => {
                        eprintln!("[{id_hilo:?}] Página {indice} error: {e}");
                        Respuesta::Error(indice, e)
                    }
                }
            };

            if self.resultados.send(respuesta).is_err() {
                break;
            }
            // Despierta a la ventana: para dibujar la página nueva o, si se descartó,
            // para que vuelva a pedirla en caso de que haga falta otra vez.
            self.ctx.request_repaint();
        }
    }

    /// Lee, decodifica y encoge una página para que quepa en `caja`.
    /// Devuelve también el tamaño original, que la ventana necesita para el zoom, y con
    /// `vinetas` sus recuadros, buscados en la imagen a tamaño completo.
    fn preparar(
        &mut self,
        indice: usize,
        caja: Tamano,
        vinetas: bool,
        encogedor: &mut Encogedor,
    ) -> Result<(Tamano, egui::ColorImage, Option<Vec<egui::Rect>>), String> {
        let inicio = Instant::now();
        let bytes = self.comic.leer(indice)?;
        let original = comic_imagen::decodificar(&bytes)?;
        let decodificada = inicio.elapsed();
        let recuadros = vinetas.then(|| buscar_recuadros(&original, indice));

        let (ancho, alto) = (original.ancho, original.alto);
        let [destino_ancho, destino_alto] = tamano_textura([ancho, alto], caja);
        let antes_de_encoger = Instant::now();
        // Si se va a ver a su tamaño o más grande, sale tal cual.
        let encogida = encogedor.encoger(original, destino_ancho, destino_alto)?;

        eprintln!(
            "[{:?}] Página {indice} lista: {ancho}x{alto} -> {destino_ancho}x{destino_alto} \
             (decodificar {:.1}ms, encoger {:.1}ms)",
            thread::current().id(),
            decodificada.as_secs_f64() * 1000.0,
            antes_de_encoger.elapsed().as_secs_f64() * 1000.0,
        );

        Ok(([ancho, alto], color_image(&encogida), recuadros))
    }
}

/// Los recuadros de una página, en fracciones de la página y en orden de manga (de
/// derecha a izquierda). La portada no se parte: se ve entera.
fn buscar_recuadros(imagen: &comic_imagen::Imagen, indice: usize) -> Vec<egui::Rect> {
    if indice == 0 {
        return Vec::new();
    }
    let inicio = Instant::now();
    let (ancho, alto) = (imagen.ancho as f32, imagen.alto as f32);
    let recuadros: Vec<egui::Rect> = comic_vinetas::detectar(
        &imagen.rgba,
        imagen.ancho,
        imagen.alto,
        comic_vinetas::Sentido::DerechaAIzquierda,
    )
    .into_iter()
    .map(|r| {
        egui::Rect::from_min_size(
            egui::pos2(r.x as f32 / ancho, r.y as f32 / alto),
            egui::vec2(r.ancho as f32 / ancho, r.alto as f32 / alto),
        )
    })
    .collect();
    eprintln!(
        "[{:?}] Página {indice}: {} recuadros ({:.1}ms)",
        thread::current().id(),
        recuadros.len(),
        inicio.elapsed().as_secs_f64() * 1000.0,
    );
    recuadros
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoge_manteniendo_la_proporcion() {
        assert_eq!(encajar([2000, 3000], [1920, 1000]), [667, 1000]);
    }

    #[test]
    fn ajustar_al_ancho_es_una_caja_sin_limite_de_alto() {
        assert_eq!(encajar([2000, 3000], [1000, u32::MAX]), [1000, 1500]);
    }

    #[test]
    fn en_pantalla_puede_agrandar_pero_la_textura_no() {
        assert_eq!(encajar([800, 1200], [1920, 1500]), [1000, 1500]);
        assert_eq!(tamano_textura([800, 1200], [1920, 1500]), [800, 1200]);
    }

    #[test]
    fn la_textura_no_pasa_del_limite_de_la_gpu() {
        assert_eq!(tamano_textura([10000, 5000], [20000, 20000]), [8192, 4096]);
    }
}
