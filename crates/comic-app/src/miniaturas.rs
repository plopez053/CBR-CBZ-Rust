//! Miniaturas de las portadas, preparadas en hilos aparte.
//!
//! La primera vez se sacan del cómic (lento: hay que abrirlo y decodificar una página
//! entera) y se guardan en disco, en JPEG, a un tamaño de sobra para cualquier
//! pantalla. Después se leen de ahí y se encogen con Lanczos3 al tamaño exacto en
//! píxeles de la tarjeta: así se dibujan 1:1, igual de nítidas que las páginas.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use comic_biblioteca::Portada;
use comic_core::Comic;
use comic_imagen::{Encogedor, Imagen};
use eframe::egui;

use crate::cola::Cola;
use crate::precarga::{encoger_para_caja, tamano_textura, Tamano};

/// Tamaño máximo de las miniaturas guardadas en disco. Una tarjeta de 150x225 puntos
/// en una pantalla con escala 3 pide 450x675: con esto sobra.
pub const CAJA_EN_DISCO: Tamano = [480, 720];
/// Calidad del JPEG en disco. Por debajo de 90 se empiezan a ver artefactos en las letras.
const CALIDAD_JPEG: u8 = 92;

/// Una miniatura que se quiere ver: de qué portada y a qué tamaño, en píxeles.
#[derive(Clone)]
pub struct Peticion {
    pub portada: Portada,
    pub caja: Tamano,
}

/// Lo que devuelve un hilo de miniaturas por cada petición.
pub enum Respuesta {
    Lista {
        huella: String,
        caja: Tamano,
        imagen: egui::ColorImage,
    },
    /// No se pudo hacer (cómic roto, página ilegible...). No se vuelve a intentar.
    Error { huella: String },
}

/// Lo que falta por hacer, con la huella y la caja como clave de cada petición.
type ColaDeMiniaturas = Cola<Peticion, (String, Tamano)>;

fn clave(peticion: &Peticion) -> (String, Tamano) {
    (peticion.portada.huella.clone(), peticion.caja)
}

/// Los hilos que preparan las miniaturas de las portadas y la cola con la que se les pide.
pub struct Miniaturas {
    cola: Arc<ColaDeMiniaturas>,
    resultados: Receiver<Respuesta>,
}

impl Miniaturas {
    /// Arranca `hilos` trabajadores que guardan las miniaturas en `carpeta`.
    pub fn nuevo(carpeta: PathBuf, hilos: usize, ctx: egui::Context) -> Miniaturas {
        if let Err(e) = fs::create_dir_all(&carpeta) {
            eprintln!("[miniaturas] No se pudo crear {}: {e}", carpeta.display());
        }

        let cola = Arc::new(Cola::nueva(clave));
        let (enviar, resultados) = mpsc::channel();

        for _ in 0..hilos.max(1) {
            let trabajador = Trabajador {
                cola: Arc::clone(&cola),
                resultados: enviar.clone(),
                carpeta: carpeta.clone(),
                ctx: ctx.clone(),
            };
            thread::spawn(move || trabajador.trabajar());
        }

        Miniaturas { cola, resultados }
    }

    /// Sustituye lo que quedaba por hacer por estas peticiones, en este orden.
    pub fn pedir(&self, peticiones: Vec<Peticion>) {
        self.cola.sustituir(peticiones);
    }

    /// Recoge las miniaturas que ya estén hechas, sin bloquear.
    pub fn listas(&self) -> impl Iterator<Item = Respuesta> + '_ {
        self.resultados.try_iter()
    }
}

impl Drop for Miniaturas {
    fn drop(&mut self) {
        self.cola.cerrar();
    }
}

struct Trabajador {
    cola: Arc<ColaDeMiniaturas>,
    resultados: Sender<Respuesta>,
    carpeta: PathBuf,
    ctx: egui::Context,
}

impl Trabajador {
    fn trabajar(self) {
        let mut encogedor = Encogedor::default();

        while let Some(peticion) = self.cola.tomar() {
            let huella = peticion.portada.huella.clone();
            let respuesta = match self.preparar(&peticion, &mut encogedor) {
                Ok(imagen) => Respuesta::Lista {
                    huella,
                    caja: peticion.caja,
                    imagen,
                },
                Err(e) => {
                    eprintln!("[miniaturas] {}: {e}", peticion.portada.ruta.display());
                    Respuesta::Error { huella }
                }
            };

            let enviada = self.resultados.send(respuesta).is_ok();
            self.cola.terminar(&peticion);
            if !enviada {
                return;
            }
            self.ctx.request_repaint();
        }
    }

    fn preparar(
        &self,
        peticion: &Peticion,
        encogedor: &mut Encogedor,
    ) -> Result<egui::ColorImage, String> {
        let grande = portada_en_disco(&self.carpeta, &peticion.portada, encogedor)?;
        encoger_para_caja(grande, peticion.caja, encogedor)
    }
}

/// La portada al tamaño de disco: la guardada en `carpeta` o, si aún no está, sacada del
/// cómic (y guardada para la próxima vez).
pub fn portada_en_disco(
    carpeta: &Path,
    portada: &Portada,
    encogedor: &mut Encogedor,
) -> Result<Imagen, String> {
    let archivo = carpeta.join(format!("{}.jpg", portada.huella));
    let guardada = fs::read(&archivo)
        .ok()
        .and_then(|bytes| comic_imagen::decodificar(&bytes).ok());
    match guardada {
        Some(imagen) => Ok(imagen),
        None => {
            let imagen = sacar_del_comic(portada, encogedor)?;
            guardar_jpeg(&archivo, &imagen, "miniaturas");
            Ok(imagen)
        }
    }
}

/// Borra la miniatura guardada de un cómic: la próxima vez se saca otra vez de su portada.
pub fn borrar_en_disco(carpeta: &Path, huella: &str) {
    let archivo = carpeta.join(format!("{huella}.jpg"));
    if let Err(e) = fs::remove_file(&archivo) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("[miniaturas] No se pudo borrar {}: {e}", archivo.display());
        }
    }
}

/// Cambia de huella la miniatura guardada de un cómic cuyo archivo se ha convertido: la
/// portada es la misma, no hace falta sacarla otra vez.
pub fn renombrar_en_disco(carpeta: &Path, antes: &str, ahora: &str) {
    let de = carpeta.join(format!("{antes}.jpg"));
    let a = carpeta.join(format!("{ahora}.jpg"));
    if let Err(e) = fs::rename(&de, &a) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("[miniaturas] No se pudo renombrar {}: {e}", de.display());
        }
    }
}

/// Abre el cómic, decodifica su portada y la deja al tamaño de disco.
fn sacar_del_comic(portada: &Portada, encogedor: &mut Encogedor) -> Result<Imagen, String> {
    let mut comic = Comic::abrir(&portada.ruta)?;
    let total = comic.paginas().len();
    if total == 0 {
        return Err("No tiene páginas".to_string());
    }
    // Si el ComicInfo.xml apunta fuera del cómic, la primera.
    let pagina = if portada.pagina < total {
        portada.pagina
    } else {
        0
    };

    let original = comic_imagen::decodificar(&comic.leer(pagina)?)?;
    let [ancho, alto] = tamano_textura([original.ancho, original.alto], CAJA_EN_DISCO);
    encogedor.encoger(original, ancho, alto)
}

/// Guarda la imagen en disco como JPEG. Se escribe primero en un archivo temporal y luego
/// se renombra: si la app se cierra a medias, no queda un JPEG cortado que se tomaría por
/// bueno. `etiqueta` es el prefijo de los mensajes de error.
pub fn guardar_jpeg(archivo: &Path, imagen: &Imagen, etiqueta: &str) {
    let temporal = archivo.with_extension("tmp");
    let resultado = comic_imagen::codificar_jpeg(imagen, CALIDAD_JPEG)
        .and_then(|bytes| fs::write(&temporal, bytes).map_err(|e| e.to_string()))
        .and_then(|()| fs::rename(&temporal, archivo).map_err(|e| e.to_string()));
    if let Err(e) = resultado {
        eprintln!("[{etiqueta}] No se pudo guardar {}: {e}", archivo.display());
        let _ = fs::remove_file(&temporal);
    }
}
