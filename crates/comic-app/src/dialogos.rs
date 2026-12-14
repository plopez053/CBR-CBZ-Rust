//! Selectores de archivos y carpetas del sistema (los de Windows, o los del escritorio
//! en Linux a través de `xdg-desktop-portal`).

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

/// Extensiones que se ven en el selector de cómics. En Linux el filtro distingue
/// mayúsculas, así que van también en mayúsculas.
const EXTENSIONES: [&str; 16] = [
    "cbz", "cbr", "cb7", "cbt", "zip", "rar", "7z", "tar", "CBZ", "CBR", "CB7", "CBT", "ZIP",
    "RAR", "7Z", "TAR",
];

/// Qué se está pidiendo en un selector de archivos o carpetas del sistema.
#[derive(Clone, Copy)]
pub enum Dialogo {
    /// Una carpeta para añadir a la biblioteca.
    CarpetaDeBiblioteca,
    /// Un cómic suelto para leerlo sin añadirlo.
    Comic,
    /// Una carpeta de imágenes para leerla como cómic.
    CarpetaDeImagenes,
    /// Uno o varios cómics sueltos para una carpeta propia de la biblioteca (su id).
    ComicsParaCarpeta(i64),
    /// Uno o varios cómics sueltos para la serie abierta.
    ComicsParaSerie,
    /// Una o varias carpetas con cómics para la serie abierta.
    CarpetasParaSerie,
    /// La carpeta donde buscar los cómics que se han movido de sitio.
    DondeBuscar,
    /// El sitio nuevo de una carpeta de la biblioteca (su id) que ya no está donde estaba.
    NuevaUbicacion(i64),
}

/// Abre el selector. El resultado llega por el canal: lo elegido, o nada si se cancela.
///
/// En Windows se abre en el hilo de la ventana y por encima de ella, como hacen todos
/// los programas. En Linux va en otro hilo: el portal tarda en contestar y, si la
/// ventana dejara de responder mientras tanto, el escritorio avisaría de que la app
/// se ha colgado.
pub fn abrir(dialogo: Dialogo, ventana: &eframe::Frame) -> Receiver<Vec<PathBuf>> {
    let (enviar, recibir) = mpsc::channel();

    #[cfg(windows)]
    {
        let selector = selector(dialogo).set_parent(ventana);
        let _ = enviar.send(elegir(selector, dialogo));
    }

    #[cfg(not(windows))]
    {
        let _ = ventana;
        std::thread::spawn(move || {
            let _ = enviar.send(elegir(selector(dialogo), dialogo));
        });
    }

    recibir
}

fn selector(dialogo: Dialogo) -> rfd::FileDialog {
    let selector = rfd::FileDialog::new();
    match dialogo {
        Dialogo::CarpetaDeBiblioteca => {
            selector.set_title("Añadir una carpeta de cómics a la biblioteca")
        }
        Dialogo::Comic => selector
            .set_title("Abrir un cómic")
            .add_filter("Cómics", &EXTENSIONES),
        Dialogo::CarpetaDeImagenes => selector.set_title("Abrir una carpeta de imágenes"),
        Dialogo::ComicsParaCarpeta(_) => selector
            .set_title("Añadir cómics a la carpeta")
            .add_filter("Cómics", &EXTENSIONES),
        Dialogo::ComicsParaSerie => selector
            .set_title("Añadir cómics a la serie")
            .add_filter("Cómics", &EXTENSIONES),
        Dialogo::CarpetasParaSerie => selector.set_title("Añadir carpetas a la serie"),
        Dialogo::DondeBuscar => selector
            .set_title("Elige la carpeta donde buscar tus cómics (se miran sus subcarpetas)"),
        Dialogo::NuevaUbicacion(_) => selector.set_title("Elige dónde está ahora esta carpeta"),
    }
}

fn elegir(selector: rfd::FileDialog, dialogo: Dialogo) -> Vec<PathBuf> {
    match dialogo {
        Dialogo::Comic => selector.pick_file().into_iter().collect(),
        Dialogo::CarpetaDeBiblioteca
        | Dialogo::CarpetaDeImagenes
        | Dialogo::DondeBuscar
        | Dialogo::NuevaUbicacion(_) => selector.pick_folder().into_iter().collect(),
        Dialogo::ComicsParaCarpeta(_) | Dialogo::ComicsParaSerie => {
            selector.pick_files().unwrap_or_default()
        }
        Dialogo::CarpetasParaSerie => selector.pick_folders().unwrap_or_default(),
    }
}
