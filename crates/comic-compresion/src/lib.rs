//! Guardar los cómics comprimidos y devolverlos a como estaban.
//!
//! Un cómic comprimido es un CBZ normal cuyas páginas están en JPEG XL en vez de en
//! JPEG o PNG. No se pierde nada:
//! - Un JPEG pasa a JXL con su información tal cual (no se vuelve a codificar) y el
//!   JXL guarda lo necesario para devolver el JPEG original byte a byte. Ocupa un 20 %
//!   menos.
//! - Un PNG (u otro formato sin pérdida) pasa a JXL sin pérdida: mismos píxeles; al
//!   volver, se devuelve un PNG.
//!
//! Antes de dar un cómic por comprimido se comprueba página a página que vuelve igual.
//! El archivo original solo se sustituye cuando el nuevo está completo y comprobado.
//!
//! El lector abre los cómics comprimidos directamente: decodifica cada página al verla.
//! Descomprimir solo hace falta para usar el cómic en otro programa que no lea JXL.
//!
//! Archivar va más allá, para lo ya leído: cada JPEG pasa al formato de `comic-archivo`
//! (un tercio menos que el JPEG, frente al 20 % del JXL), también sin perder nada y
//! comprobando que vuelve igual. Tarda unos segundos por página en cada sentido. Lo que
//! ese formato no admite (PNG, JPEG raros...) va en JPEG XL.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use comic_core::{es_imagen, Comic, Compresion, Formato};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// Lo que quedó al terminar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hecho {
    /// Dónde está ahora el cómic. Cambia la extensión si el original no era un CBZ.
    pub ruta: PathBuf,
    pub paginas: usize,
    /// Tamaño del archivo antes y después, en bytes.
    pub antes: u64,
    pub despues: u64,
}

/// Comprimir (JPEG XL), archivar (lo más pequeño) o devolver a como estaba.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accion {
    Comprimir,
    Archivar,
    Descomprimir,
}

impl Accion {
    /// Lo que se está haciendo, para mostrarlo: "Comprimiendo", "Archivando"...
    pub fn gerundio(self) -> &'static str {
        match self {
            Accion::Comprimir => "Comprimiendo",
            Accion::Archivar => "Archivando",
            Accion::Descomprimir => "Restaurando",
        }
    }
}

/// Sufijo del archivo a medio escribir, al lado del original.
const SUFIJO_PARCIAL: &str = ".parcial";

/// Comprime el cómic de `ruta` (CBZ, CBR, CB7 o CBT) en un CBZ con las páginas en JPEG
/// XL, sin perder nada, y sustituye el original. Trabaja con `hilos` hilos; `avance`
/// recibe (páginas hechas, total) y, si `cancelar` se pone a `true`, se para y deja
/// el original como estaba.
pub fn comprimir(
    ruta: &Path,
    hilos: usize,
    cancelar: &AtomicBool,
    avance: impl Fn(usize, usize) + Sync,
) -> Result<Hecho, String> {
    convertir(ruta, Accion::Comprimir, hilos, cancelar, &avance)
}

/// Archiva el cómic: sus JPEG pasan al formato de `comic-archivo` (lo demás, a JPEG XL),
/// sin perder nada, y sustituye el original. Mucho más lento que [`comprimir`].
pub fn archivar(
    ruta: &Path,
    hilos: usize,
    cancelar: &AtomicBool,
    avance: impl Fn(usize, usize) + Sync,
) -> Result<Hecho, String> {
    convertir(ruta, Accion::Archivar, hilos, cancelar, &avance)
}

/// Devuelve un cómic comprimido o archivado a un CBZ con sus JPEG originales (o PNG,
/// para las páginas que no eran JPEG).
pub fn descomprimir(
    ruta: &Path,
    hilos: usize,
    cancelar: &AtomicBool,
    avance: impl Fn(usize, usize) + Sync,
) -> Result<Hecho, String> {
    convertir(ruta, Accion::Descomprimir, hilos, cancelar, &avance)
}

/// Cómo están guardadas las páginas de un cómic.
pub fn compresion(ruta: &Path) -> Result<Compresion, String> {
    Ok(Comic::abrir(ruta)?.compresion())
}

/// Una página convertida, o un archivo que va tal cual.
struct Entrada {
    nombre: String,
    bytes: Vec<u8>,
    comprimir_en_zip: bool,
}

fn convertir(
    ruta: &Path,
    accion: Accion,
    hilos: usize,
    cancelar: &AtomicBool,
    avance: &(impl Fn(usize, usize) + Sync),
) -> Result<Hecho, String> {
    let mut comic = Comic::abrir(ruta)?;
    if comic.formato() == Formato::Carpeta {
        return Err("Es una carpeta de imágenes, no un archivo".to_string());
    }
    let antes = fs::metadata(ruta).map_err(|e| e.to_string())?.len();
    let total = comic.paginas().len();
    if total == 0 {
        return Err("No tiene páginas".to_string());
    }
    match (accion, comic.compresion()) {
        (Accion::Comprimir, Compresion::JpegXl) => return Err("Ya está comprimido".to_string()),
        (Accion::Comprimir | Accion::Archivar, Compresion::Archivo) => {
            return Err("Ya está archivado".to_string())
        }
        (Accion::Descomprimir, Compresion::Ninguna) => return Err("No está comprimido".to_string()),
        _ => {}
    }

    let destino = ruta_final(ruta);
    if destino != ruta && destino.exists() {
        return Err(format!("Ya existe {}", destino.display()));
    }
    let parcial = con_sufijo(&destino, SUFIJO_PARCIAL);

    let resultado = escribir(&mut comic, &parcial, accion, hilos.max(1), cancelar, avance);
    // El cómic se cierra antes de tocar su archivo.
    drop(comic);
    if let Err(e) = resultado {
        let _ = fs::remove_file(&parcial);
        return Err(e);
    }

    let despues = fs::metadata(&parcial).map_err(|e| e.to_string())?.len();
    sustituir(ruta, &parcial, &destino)?;

    Ok(Hecho {
        ruta: destino,
        paginas: total,
        antes,
        despues,
    })
}

/// El cómic convertido siempre es un CBZ: `tomo.cbr` pasa a `tomo.cbz`.
fn ruta_final(ruta: &Path) -> PathBuf {
    let extension = ruta
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if extension == "cbz" {
        ruta.to_path_buf()
    } else {
        ruta.with_extension("cbz")
    }
}

fn con_sufijo(ruta: &Path, sufijo: &str) -> PathBuf {
    let mut nombre = ruta.file_name().unwrap_or_default().to_os_string();
    nombre.push(sufijo);
    ruta.with_file_name(nombre)
}

/// Pone `nuevo` en el sitio de `original` (en `destino`, que es `original` o el mismo
/// nombre con `.cbz`). Si algo falla a medias, el original vuelve a su sitio.
fn sustituir(original: &Path, nuevo: &Path, destino: &Path) -> Result<(), String> {
    let apartado = con_sufijo(original, ".anterior");
    fs::rename(original, &apartado)
        .map_err(|e| format!("No se pudo apartar {}: {e}", original.display()))?;
    if let Err(e) = fs::rename(nuevo, destino) {
        let _ = fs::rename(&apartado, original);
        let _ = fs::remove_file(nuevo);
        return Err(format!("No se pudo escribir {}: {e}", destino.display()));
    }
    fs::remove_file(&apartado).map_err(|e| format!("No se pudo borrar {}: {e}", apartado.display()))
}

/// Escribe en `parcial` el cómic convertido. Las páginas se leen en orden en este
/// hilo (los RAR solo se leen hacia delante) y se convierten en `hilos` hilos; el
/// zip se escribe en el orden original según van llegando.
fn escribir(
    comic: &mut Comic,
    parcial: &Path,
    accion: Accion,
    hilos: usize,
    cancelar: &AtomicBool,
    avance: &(impl Fn(usize, usize) + Sync),
) -> Result<(), String> {
    let archivo = File::create(parcial).map_err(|e| e.to_string())?;
    let mut zip = ZipWriter::new(BufWriter::new(archivo));
    let nombres: Vec<String> = comic.archivos().to_vec();
    let total = nombres.len();
    let paginas = comic.paginas().len();

    // Las páginas van a los hilos por aquí (con un tope, para no cargar el cómic
    // entero en memoria) y vuelven convertidas por `resultados`.
    let (enviar_trabajo, trabajo) = mpsc::sync_channel::<(usize, String, Vec<u8>)>(hilos * 2);
    let trabajo = std::sync::Mutex::new(trabajo);
    let (enviar_resultado, resultados) = mpsc::channel::<(usize, Result<Entrada, String>)>();

    thread::scope(|ambito| {
        // Se mueve dentro para soltarlo pase lo que pase: si no, al fallar una página
        // los hilos se quedarían esperando trabajo y el ámbito, esperándolos a ellos.
        let enviar_trabajo = enviar_trabajo;
        for _ in 0..hilos {
            let trabajo = &trabajo;
            let enviar_resultado = enviar_resultado.clone();
            ambito.spawn(move || loop {
                let recibido = trabajo.lock().map(|t| t.recv());
                let Ok(Ok((indice, nombre, bytes))) = recibido else {
                    break;
                };
                let resultado = convertir_pagina(&nombre, bytes, accion);
                if enviar_resultado.send((indice, resultado)).is_err() {
                    break;
                }
            });
        }
        drop(enviar_resultado);

        let resultado = (|| -> Result<(), String> {
            let mut pendientes: BTreeMap<usize, Entrada> = BTreeMap::new();
            let mut siguiente = 0;
            let mut hechas = 0;
            avance(0, paginas);

            // Los nombres ya escritos: dos páginas distintas pueden acabar con el mismo.
            let mut usados: HashSet<String> = HashSet::new();
            let mut escribir_listas = |pendientes: &mut BTreeMap<usize, Entrada>,
                                       siguiente: &mut usize|
             -> Result<(), String> {
                while let Some(entrada) = pendientes.remove(siguiente) {
                    let nombre = nombre_libre(&mut usados, &entrada.nombre, &nombres[*siguiente]);
                    anadir_al_zip(&mut zip, &nombre, &entrada)?;
                    *siguiente += 1;
                }
                Ok(())
            };

            for (indice, nombre) in nombres.iter().enumerate() {
                if cancelar.load(Ordering::Relaxed) {
                    return Err("Cancelado".to_string());
                }
                let bytes = comic.leer_archivo(nombre)?;
                if es_imagen(nombre) {
                    // Si todos los hilos están ocupados, aquí se espera: así nunca hay más
                    // de unas pocas páginas en memoria.
                    enviar_trabajo
                        .send((indice, nombre.clone(), bytes))
                        .map_err(|_| "Los hilos de conversión han fallado".to_string())?;
                } else {
                    pendientes.insert(
                        indice,
                        Entrada {
                            nombre: nombre.clone(),
                            bytes,
                            comprimir_en_zip: true,
                        },
                    );
                }
                // Recoge lo que haya terminado sin esperar, para ir escribiendo.
                while let Ok((indice, resultado)) = resultados.try_recv() {
                    pendientes.insert(indice, resultado?);
                    hechas += 1;
                    avance(hechas, paginas);
                }
                escribir_listas(&mut pendientes, &mut siguiente)?;
            }
            // Lo que falta por llegar. (Los hilos se quedan esperando más trabajo hasta que
            // se suelte `enviar_trabajo`, ya fuera de aquí.)
            while siguiente < total {
                if cancelar.load(Ordering::Relaxed) {
                    return Err("Cancelado".to_string());
                }
                match resultados.recv() {
                    Ok((indice, resultado)) => {
                        pendientes.insert(indice, resultado?);
                        hechas += 1;
                        avance(hechas, paginas);
                    }
                    Err(_) => return Err("Los hilos de conversión han fallado".to_string()),
                }
                escribir_listas(&mut pendientes, &mut siguiente)?;
            }
            Ok(())
        })();
        drop(enviar_trabajo);
        resultado
    })?;

    zip.finish()
        .and_then(|mut w| w.flush().map_err(zip::result::ZipError::Io))
        .map_err(|e| e.to_string())
}

fn anadir_al_zip<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    nombre: &str,
    entrada: &Entrada,
) -> Result<(), String> {
    // Las páginas ya van comprimidas: guardarlas tal cual hace el zip más rápido de
    // abrir y no ocupa más.
    let metodo = if entrada.comprimir_en_zip {
        CompressionMethod::Deflated
    } else {
        CompressionMethod::Stored
    };
    let opciones = SimpleFileOptions::default()
        .compression_method(metodo)
        .large_file(entrada.bytes.len() >= u32::MAX as usize);
    zip.start_file(nombre, opciones)
        .map_err(|e| format!("{nombre}: {e}"))?;
    zip.write_all(&entrada.bytes).map_err(|e| e.to_string())
}

/// Convierte una página en el sentido que diga `accion` y comprueba que vuelve igual.
fn convertir_pagina(nombre: &str, bytes: Vec<u8>, accion: Accion) -> Result<Entrada, String> {
    let resultado = match accion {
        Accion::Comprimir => comprimir_pagina(nombre, &bytes),
        Accion::Archivar => archivar_pagina(nombre, &bytes),
        Accion::Descomprimir => descomprimir_pagina(nombre, &bytes),
    };
    resultado.map_err(|e| format!("{nombre}: {e}"))
}

fn comprimir_pagina(nombre: &str, bytes: &[u8]) -> Result<Entrada, String> {
    if comic_jxl::es_jxl(bytes) {
        // Ya estaba: va tal cual.
        return Ok(Entrada {
            nombre: nombre.to_string(),
            bytes: bytes.to_vec(),
            comprimir_en_zip: false,
        });
    }

    let jxl = if es_jpeg(bytes) {
        let jxl = comic_jxl::transcodificar_jpeg(bytes, comic_jxl::ESFUERZO_NORMAL)
            .map_err(|e| e.to_string())?;
        let vuelta = comic_jxl::reconstruir_jpeg(&jxl).map_err(|e| e.to_string())?;
        if vuelta != bytes {
            return Err("el JPEG no vuelve igual".to_string());
        }
        jxl
    } else {
        let imagen = comic_imagen::decodificar(bytes)?;
        let (gris, opaca) = comic_imagen::gris_y_opaca(&imagen.rgba);
        let (canales, pixeles) = aplanar(&imagen.rgba, gris, opaca);
        let jxl = comic_jxl::codificar_pixeles(
            &pixeles,
            imagen.ancho,
            imagen.alto,
            canales,
            comic_jxl::ESFUERZO_NORMAL,
        )
        .map_err(|e| e.to_string())?;
        let vuelta = comic_jxl::decodificar(&jxl).map_err(|e| e.to_string())?;
        if vuelta.rgba != imagen.rgba {
            return Err("los píxeles no vuelven iguales".to_string());
        }
        jxl
    };

    Ok(Entrada {
        nombre: cambiar_extension(nombre, "jxl"),
        bytes: jxl,
        comprimir_en_zip: false,
    })
}

/// Una página al formato de archivo si es un JPEG que admite; si no, a JPEG XL como al
/// comprimir. Una página en JPEG XL que venía de un JPEG vuelve a él y se archiva.
fn archivar_pagina(nombre: &str, bytes: &[u8]) -> Result<Entrada, String> {
    if comic_archivo::es_archivo(bytes) {
        return Ok(Entrada {
            nombre: nombre.to_string(),
            bytes: bytes.to_vec(),
            comprimir_en_zip: false,
        });
    }
    let jpeg = if comic_jxl::es_jxl(bytes) {
        match comic_jxl::reconstruir_jpeg(bytes) {
            Ok(jpeg) => jpeg,
            // Un JXL que no viene de un JPEG (un PNG comprimido): se queda como está.
            Err(comic_jxl::Fallo::SinJpeg) => {
                return Ok(Entrada {
                    nombre: nombre.to_string(),
                    bytes: bytes.to_vec(),
                    comprimir_en_zip: false,
                })
            }
            Err(e) => return Err(e.to_string()),
        }
    } else if es_jpeg(bytes) {
        bytes.to_vec()
    } else {
        return comprimir_pagina(nombre, bytes);
    };

    match comic_archivo::comprimir_pagina(&jpeg) {
        Some(archivada) => {
            if comic_archivo::descomprimir_pagina(&archivada)? != jpeg {
                return Err("la página archivada no vuelve igual".to_string());
            }
            Ok(Entrada {
                nombre: cambiar_extension(nombre, "car"),
                bytes: archivada,
                comprimir_en_zip: false,
            })
        }
        // No lo admite (un JPEG aritmético o de 12 bits, por ejemplo): en JPEG XL.
        None if comic_jxl::es_jxl(bytes) => Ok(Entrada {
            nombre: nombre.to_string(),
            bytes: bytes.to_vec(),
            comprimir_en_zip: false,
        }),
        None => comprimir_pagina(nombre, &jpeg),
    }
}

fn descomprimir_pagina(nombre: &str, bytes: &[u8]) -> Result<Entrada, String> {
    if comic_archivo::es_archivo(bytes) {
        return Ok(Entrada {
            nombre: nombre_restaurado(nombre, "jpg"),
            bytes: comic_archivo::descomprimir_pagina(bytes)?,
            comprimir_en_zip: false,
        });
    }
    if !comic_jxl::es_jxl(bytes) {
        return Ok(Entrada {
            nombre: nombre.to_string(),
            bytes: bytes.to_vec(),
            comprimir_en_zip: false,
        });
    }
    match comic_jxl::reconstruir_jpeg(bytes) {
        Ok(jpeg) => Ok(Entrada {
            nombre: nombre_restaurado(nombre, "jpg"),
            bytes: jpeg,
            comprimir_en_zip: false,
        }),
        Err(comic_jxl::Fallo::SinJpeg) => {
            let decodificada = comic_jxl::decodificar(bytes).map_err(|e| e.to_string())?;
            let imagen = comic_imagen::Imagen {
                ancho: decodificada.ancho,
                alto: decodificada.alto,
                rgba: decodificada.rgba,
            };
            let png = comic_imagen::codificar_png(&imagen)?;
            if comic_imagen::decodificar(&png)?.rgba != imagen.rgba {
                return Err("el PNG no vuelve igual".to_string());
            }
            Ok(Entrada {
                nombre: nombre_restaurado(nombre, "png"),
                bytes: png,
                comprimir_en_zip: false,
            })
        }
        Err(e) => Err(e.to_string()),
    }
}

/// De RGBA a los canales justos: gris, gris y alfa, RGB o RGBA.
fn aplanar(rgba: &[u8], gris: bool, opaca: bool) -> (u32, Vec<u8>) {
    let canales = match (gris, opaca) {
        (true, true) => 1,
        (true, false) => 2,
        (false, true) => 3,
        (false, false) => 4,
    };
    let pixeles = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            let valores = if gris { [r, a, 0, 0] } else { [r, g, b, a] };
            valores.into_iter().take(canales)
        })
        .collect();
    (canales as u32, pixeles)
}

fn es_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xd8, 0xff])
}

/// `capitulo/01.jpg` -> `capitulo/01.jxl`. Sin extensión, se añade.
fn cambiar_extension(nombre: &str, extension: &str) -> String {
    format!("{}.{extension}", sin_extension(nombre))
}

/// El nombre sin su última extensión (solo la del archivo, no la de una carpeta con punto).
fn sin_extension(nombre: &str) -> &str {
    let inicio_archivo = nombre.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match nombre[inicio_archivo..].rfind('.') {
        Some(punto) => &nombre[..inicio_archivo + punto],
        None => nombre,
    }
}

/// El nombre con el que se guarda una página en el zip. Normalmente es el suyo, pero
/// `001.jpg` y `001.png` pasan las dos a `001.jxl`: la segunda conserva entero su nombre
/// original (`001.png.jxl`), y `nombre_restaurado` sabe deshacerlo. Si aun así chocara
/// (nombres repetidos en el original), se numera.
fn nombre_libre(usados: &mut HashSet<String>, nuevo: &str, original: &str) -> String {
    let mut nombre = nuevo.to_string();
    if usados.contains(&nombre) {
        let extension = nuevo
            .get(sin_extension(nuevo).len() + 1..)
            .unwrap_or_default();
        nombre = format!("{original}.{extension}");
        let mut n = 2;
        while usados.contains(&nombre) {
            nombre = format!("{} ({n}).{extension}", sin_extension(nuevo));
            n += 1;
        }
    }
    usados.insert(nombre.clone());
    nombre
}

/// El nombre de una página al restaurarla: la extensión que le toca por su contenido.
/// `001.png.jxl` (lo que sale cuando `001.jpg` y `001.png` chocaban) vuelve a `001.png`.
fn nombre_restaurado(nombre: &str, extension: &str) -> String {
    let base = sin_extension(nombre);
    let conserva = Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            ["jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff"]
                .contains(&e.to_ascii_lowercase().as_str())
        });
    if conserva {
        base.to_string()
    } else {
        format!("{base}.{extension}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;
    use std::io::Write;

    fn jpeg(ancho: u32, alto: u32, semilla: u8) -> Vec<u8> {
        let rgb: Vec<u8> = (0..ancho * alto)
            .flat_map(|i| {
                let v = ((i * 7) % 256) as u8 ^ semilla;
                [v, v, v]
            })
            .collect();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 80)
            .encode(&rgb, ancho, alto, image::ExtendedColorType::Rgb8)
            .unwrap();
        bytes
    }

    fn png(ancho: u32, alto: u32) -> Vec<u8> {
        let gris: Vec<u8> = (0..ancho * alto).map(|i| (i * 13 % 256) as u8).collect();
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&gris, ancho, alto, image::ExtendedColorType::L8)
            .unwrap();
        bytes
    }

    fn cbz(ruta: &Path, archivos: &[(&str, &[u8])]) {
        let mut zip = ZipWriter::new(File::create(ruta).unwrap());
        for (nombre, bytes) in archivos {
            zip.start_file(*nombre, SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn leer_todo(ruta: &Path) -> Vec<(String, Vec<u8>)> {
        let mut comic = Comic::abrir(ruta).unwrap();
        comic
            .archivos()
            .to_vec()
            .into_iter()
            .map(|n| {
                let bytes = comic.leer_archivo(&n).unwrap();
                (n, bytes)
            })
            .collect()
    }

    #[test]
    fn comprime_y_descomprime_volviendo_a_los_bytes_originales() {
        let carpeta = tempfile::tempdir().unwrap();
        let ruta = carpeta.path().join("tomo.cbz");
        let (p1, p2, p3) = (jpeg(64, 48, 0), png(40, 30), jpeg(32, 32, 9));
        let info = b"<ComicInfo><Series>Prueba</Series></ComicInfo>";
        cbz(
            &ruta,
            &[
                ("ComicInfo.xml", info),
                ("cap/01.jpg", &p1),
                ("cap/02.png", &p2),
                ("cap/03.JPEG", &p3),
            ],
        );
        let original = fs::metadata(&ruta).unwrap().len();

        let sin_cancelar = AtomicBool::new(false);
        let hecho = comprimir(&ruta, 2, &sin_cancelar, |_, _| {}).unwrap();
        assert_eq!(hecho.ruta, ruta);
        assert_eq!(hecho.paginas, 3);
        assert_eq!(hecho.antes, original);
        assert_eq!(compresion(&ruta).unwrap(), Compresion::JpegXl);
        assert!(!carpeta.path().join("tomo.cbz.parcial").exists());
        assert!(!carpeta.path().join("tomo.cbz.anterior").exists());

        let nombres: Vec<String> = leer_todo(&ruta).into_iter().map(|(n, _)| n).collect();
        assert_eq!(
            nombres,
            ["ComicInfo.xml", "cap/01.jxl", "cap/02.jxl", "cap/03.jxl"]
        );
        assert_eq!(
            comprimir(&ruta, 2, &sin_cancelar, |_, _| {}),
            Err("Ya está comprimido".to_string())
        );
        descomprimir(&ruta, 2, &sin_cancelar, |_, _| {}).unwrap();

        let vuelta = leer_todo(&ruta);
        assert_eq!(vuelta[0], ("ComicInfo.xml".to_string(), info.to_vec()));
        assert_eq!(vuelta[1], ("cap/01.jpg".to_string(), p1));
        assert_eq!(vuelta[2].0, "cap/02.png");
        assert_eq!(
            comic_imagen::decodificar(&vuelta[2].1).unwrap().rgba,
            comic_imagen::decodificar(&p2).unwrap().rgba
        );
        assert_eq!(vuelta[3], ("cap/03.jpg".to_string(), p3));
        assert_eq!(compresion(&ruta).unwrap(), Compresion::Ninguna);
    }

    #[test]
    fn dos_paginas_con_el_mismo_nombre_y_distinta_extension_no_chocan() {
        let carpeta = tempfile::tempdir().unwrap();
        let ruta = carpeta.path().join("tomo.cbz");
        let (p1, p2, p3) = (jpeg(64, 48, 0), png(40, 30), jpeg(32, 32, 9));
        cbz(
            &ruta,
            &[("000 (1).jpg", &p1), ("000 (1).png", &p2), ("001.jpg", &p3)],
        );

        let sin_cancelar = AtomicBool::new(false);
        comprimir(&ruta, 2, &sin_cancelar, |_, _| {}).unwrap();
        let nombres: Vec<String> = leer_todo(&ruta).into_iter().map(|(n, _)| n).collect();
        assert_eq!(nombres, ["000 (1).jxl", "000 (1).png.jxl", "001.jxl"]);

        descomprimir(&ruta, 2, &sin_cancelar, |_, _| {}).unwrap();
        let vuelta = leer_todo(&ruta);
        assert_eq!(vuelta[0], ("000 (1).jpg".to_string(), p1));
        assert_eq!(vuelta[1].0, "000 (1).png");
        assert_eq!(
            comic_imagen::decodificar(&vuelta[1].1).unwrap().rgba,
            comic_imagen::decodificar(&p2).unwrap().rgba
        );
        assert_eq!(vuelta[2], ("001.jpg".to_string(), p3));
    }

    #[test]
    fn nombres_libres_y_restaurados() {
        let mut usados = HashSet::new();
        assert_eq!(
            nombre_libre(&mut usados, "a/01.jxl", "a/01.jpg"),
            "a/01.jxl"
        );
        assert_eq!(
            nombre_libre(&mut usados, "a/01.jxl", "a/01.png"),
            "a/01.png.jxl"
        );
        // Un nombre repetido en el original: se numera.
        assert_eq!(
            nombre_libre(&mut usados, "a/01.jxl", "a/01.png"),
            "a/01 (2).jxl"
        );
        assert_eq!(nombre_restaurado("a/01.png.jxl", "png"), "a/01.png");
        assert_eq!(nombre_restaurado("a/01.jpg.car", "jpg"), "a/01.jpg");
        assert_eq!(nombre_restaurado("a.v2/01.jxl", "jpg"), "a.v2/01.jpg");
        assert_eq!(nombre_restaurado("01.jxl", "png"), "01.png");
    }

    #[test]
    fn archiva_y_restaura_volviendo_a_los_bytes_originales() {
        let carpeta = tempfile::tempdir().unwrap();
        let ruta = carpeta.path().join("tomo.cbz");
        let (p1, p2, p3) = (jpeg(64, 48, 0), png(40, 30), jpeg(32, 32, 9));
        cbz(&ruta, &[("01.jpg", &p1), ("02.png", &p2), ("03.jpg", &p3)]);
        let sin_cancelar = AtomicBool::new(false);

        // Se puede archivar directamente o después de comprimir.
        comprimir(&ruta, 2, &sin_cancelar, |_, _| {}).unwrap();
        archivar(&ruta, 2, &sin_cancelar, |_, _| {}).unwrap();
        assert_eq!(compresion(&ruta).unwrap(), Compresion::Archivo);
        let nombres: Vec<String> = leer_todo(&ruta).into_iter().map(|(n, _)| n).collect();
        assert_eq!(nombres, ["01.car", "02.jxl", "03.car"]);
        assert_eq!(
            archivar(&ruta, 2, &sin_cancelar, |_, _| {}),
            Err("Ya está archivado".to_string())
        );
        // El lector abre las páginas archivadas.
        let mut comic = Comic::abrir(&ruta).unwrap();
        let primera = comic_imagen::decodificar(&comic.leer(0).unwrap()).unwrap();
        assert_eq!((primera.ancho, primera.alto), (64, 48));
        drop(comic);

        descomprimir(&ruta, 2, &sin_cancelar, |_, _| {}).unwrap();
        let vuelta = leer_todo(&ruta);
        assert_eq!(vuelta[0], ("01.jpg".to_string(), p1));
        assert_eq!(vuelta[2], ("03.jpg".to_string(), p3));
        assert_eq!(
            comic_imagen::decodificar(&vuelta[1].1).unwrap().rgba,
            comic_imagen::decodificar(&p2).unwrap().rgba
        );
    }

    #[test]
    fn un_cbr_que_es_zip_pasa_a_cbz() {
        let carpeta = tempfile::tempdir().unwrap();
        let ruta = carpeta.path().join("tomo.cbr");
        cbz(&ruta, &[("01.jpg", &jpeg(16, 16, 1))]);
        let hecho = comprimir(&ruta, 1, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!(hecho.ruta, carpeta.path().join("tomo.cbz"));
        assert!(!ruta.exists());
        assert!(hecho.ruta.exists());
    }

    #[test]
    fn cancelar_deja_el_original_como_estaba() {
        let carpeta = tempfile::tempdir().unwrap();
        let ruta = carpeta.path().join("tomo.cbz");
        let pagina = jpeg(16, 16, 2);
        cbz(&ruta, &[("01.jpg", &pagina), ("02.jpg", &pagina)]);
        let antes = fs::read(&ruta).unwrap();
        let cancelar = AtomicBool::new(true);
        assert_eq!(
            comprimir(&ruta, 1, &cancelar, |_, _| {}),
            Err("Cancelado".to_string())
        );
        assert_eq!(fs::read(&ruta).unwrap(), antes);
        assert!(!carpeta.path().join("tomo.cbz.parcial").exists());
    }

    #[test]
    fn avisa_del_progreso() {
        let carpeta = tempfile::tempdir().unwrap();
        let ruta = carpeta.path().join("tomo.cbz");
        let pagina = jpeg(16, 16, 3);
        cbz(
            &ruta,
            &[
                ("01.jpg", &pagina),
                ("02.jpg", &pagina),
                ("03.jpg", &pagina),
            ],
        );
        let avisos = std::sync::Mutex::new(Vec::new());
        comprimir(&ruta, 2, &AtomicBool::new(false), |h, t| {
            avisos.lock().unwrap().push((h, t));
        })
        .unwrap();
        let avisos = avisos.into_inner().unwrap();
        assert_eq!(avisos.first(), Some(&(0, 3)));
        assert_eq!(avisos.last(), Some(&(3, 3)));
    }

    #[test]
    fn cambia_la_extension_respetando_la_carpeta() {
        assert_eq!(cambiar_extension("cap.1/01.jpg", "jxl"), "cap.1/01.jxl");
        assert_eq!(cambiar_extension("01", "jxl"), "01.jxl");
        assert_eq!(cambiar_extension("a\\b.PNG", "jxl"), "a\\b.jxl");
    }
}
