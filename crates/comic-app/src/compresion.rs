//! Comprimir y descomprimir cómics de la biblioteca en un hilo aparte, de uno en uno,
//! con una cola a la que se pueden ir añadiendo más.
//!
//! Cada cómic tarda unos segundos (sus páginas se convierten en paralelo); la interfaz
//! enseña por cuál va y, al acabar cada uno, avisa a la biblioteca de que el archivo ha
//! cambiado para que el progreso y la portada sigan siendo los suyos.

use std::collections::VecDeque;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use comic_compresion::{Accion, Hecho};
use eframe::egui;

/// Un cómic que comprimir o descomprimir.
#[derive(Clone, Debug)]
pub struct Trabajo {
    pub ruta: PathBuf,
    /// Cómo se muestra el cómic, para decir por cuál se va.
    pub nombre: String,
    pub accion: Accion,
}

/// Lo que se cuenta de cada cómic al terminarlo.
pub struct Terminado {
    pub trabajo: Trabajo,
    pub resultado: Result<Hecho, String>,
}

/// Por dónde va el hilo, para la interfaz.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Estado {
    /// Cuántos cómics se han terminado (bien o mal) y cuántos se han pedido en total.
    pub hechos: usize,
    pub total: usize,
    /// Páginas convertidas del cómic en curso y páginas que tiene.
    pub paginas_hechas: usize,
    pub paginas_total: usize,
    pub accion: Option<Accion>,
}

struct Compartido {
    cola: Mutex<VecDeque<Trabajo>>,
    /// El nombre del cómic en curso, si hay uno, y lo que se le está haciendo.
    en_curso: Mutex<Option<(String, Accion)>>,
    hechos: AtomicUsize,
    total: AtomicUsize,
    paginas_hechas: AtomicUsize,
    paginas_total: AtomicUsize,
    cancelar: AtomicBool,
    /// Hay un hilo trabajando.
    activo: AtomicBool,
}

/// La cola de compresión: un hilo que va comprimiendo o restaurando cómics de uno en uno,
/// con su estado compartido por atómicos para que la interfaz lo pinte sin esperar.
pub struct Compresion {
    compartido: Arc<Compartido>,
    terminados: Receiver<Terminado>,
    enviar: Sender<Terminado>,
    hilos_por_comic: usize,
}

impl Compresion {
    pub fn nueva() -> Compresion {
        let (enviar, terminados) = mpsc::channel();
        // Un hilo para la interfaz, el resto para convertir páginas.
        let hilos_por_comic = thread::available_parallelism()
            .map_or(2, |n| n.get())
            .saturating_sub(1)
            .max(1);
        Compresion {
            compartido: Arc::new(Compartido {
                cola: Mutex::new(VecDeque::new()),
                en_curso: Mutex::new(None),
                hechos: AtomicUsize::new(0),
                total: AtomicUsize::new(0),
                paginas_hechas: AtomicUsize::new(0),
                paginas_total: AtomicUsize::new(0),
                cancelar: AtomicBool::new(false),
                activo: AtomicBool::new(false),
            }),
            terminados,
            enviar,
            hilos_por_comic,
        }
    }

    /// Si hay trabajo en marcha o en cola.
    pub fn activa(&self) -> bool {
        self.compartido.activo.load(Ordering::Acquire)
    }

    /// Una foto del avance, para la barra lateral.
    pub fn estado(&self) -> Estado {
        let c = &self.compartido;
        Estado {
            hechos: c.hechos.load(Ordering::Relaxed),
            total: c.total.load(Ordering::Relaxed),
            paginas_hechas: c.paginas_hechas.load(Ordering::Relaxed),
            paginas_total: c.paginas_total.load(Ordering::Relaxed),
            accion: c
                .en_curso
                .lock()
                .ok()
                .and_then(|e| e.as_ref().map(|(_, a)| *a)),
        }
    }

    /// Añade cómics a la cola y, si no hay nadie trabajando, empieza. Los que ya
    /// estuvieran en la cola no se repiten.
    pub fn pedir(&mut self, trabajos: Vec<Trabajo>, ctx: &egui::Context) {
        let compartido = Arc::clone(&self.compartido);
        {
            let mut cola = compartido.cola.lock().unwrap_or_else(|e| e.into_inner());
            let mut nuevos = 0;
            for trabajo in trabajos {
                if cola.iter().any(|t| t.ruta == trabajo.ruta) {
                    continue;
                }
                cola.push_back(trabajo);
                nuevos += 1;
            }
            compartido.total.fetch_add(nuevos, Ordering::Relaxed);
        }
        if compartido.activo.swap(true, Ordering::AcqRel) {
            return;
        }
        compartido.hechos.store(0, Ordering::Relaxed);
        let total = compartido.cola.lock().map_or(0, |c| c.len());
        compartido.total.store(total, Ordering::Relaxed);
        compartido.cancelar.store(false, Ordering::Relaxed);

        let enviar = self.enviar.clone();
        let hilos = self.hilos_por_comic;
        let ctx = ctx.clone();
        thread::spawn(move || {
            loop {
                let siguiente = compartido
                    .cola
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .front()
                    .cloned();
                let Some(trabajo) = siguiente else {
                    break;
                };
                if compartido.cancelar.load(Ordering::Relaxed) {
                    // Se vacía la cola: lo que quedaba no se hace.
                    compartido
                        .cola
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear();
                    break;
                }
                if let Ok(mut en_curso) = compartido.en_curso.lock() {
                    *en_curso = Some((trabajo.nombre.clone(), trabajo.accion));
                }
                compartido.paginas_hechas.store(0, Ordering::Relaxed);
                compartido.paginas_total.store(0, Ordering::Relaxed);

                let avance = |hechas: usize, total: usize| {
                    compartido.paginas_hechas.store(hechas, Ordering::Relaxed);
                    compartido.paginas_total.store(total, Ordering::Relaxed);
                    ctx.request_repaint();
                };
                let resultado = match trabajo.accion {
                    Accion::Comprimir => comic_compresion::comprimir(
                        &trabajo.ruta,
                        hilos,
                        &compartido.cancelar,
                        avance,
                    ),
                    Accion::Archivar => comic_compresion::archivar(
                        &trabajo.ruta,
                        hilos,
                        &compartido.cancelar,
                        avance,
                    ),
                    Accion::Descomprimir => comic_compresion::descomprimir(
                        &trabajo.ruta,
                        hilos,
                        &compartido.cancelar,
                        avance,
                    ),
                };
                match &resultado {
                    Ok(hecho) => eprintln!(
                        "[compresion] {}: {} -> {} ({} %)",
                        trabajo.nombre,
                        mb(hecho.antes),
                        mb(hecho.despues),
                        hecho.despues * 100 / hecho.antes.max(1)
                    ),
                    Err(e) => eprintln!("[compresion] {}: {e}", trabajo.nombre),
                }

                compartido
                    .cola
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front();
                compartido.hechos.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut en_curso) = compartido.en_curso.lock() {
                    *en_curso = None;
                }
                let _ = enviar.send(Terminado { trabajo, resultado });
                ctx.request_repaint();
            }
            compartido.activo.store(false, Ordering::Release);
            ctx.request_repaint();
        });
    }

    /// Para el cómic en curso (su archivo se queda como estaba) y olvida los que quedaban.
    pub fn cancelar(&self) {
        self.compartido.cancelar.store(true, Ordering::Relaxed);
    }

    /// Los cómics terminados desde la última vez.
    pub fn terminados(&self) -> Vec<Terminado> {
        let mut lista = Vec::new();
        while let Ok(terminado) = self.terminados.try_recv() {
            lista.push(terminado);
        }
        lista
    }
}

/// Megabytes con un decimal, para los mensajes.
pub fn mb(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 1000.0 {
        format!("{:.2} GB", mb / 1000.0)
    } else {
        format!("{mb:.0} MB")
    }
}
