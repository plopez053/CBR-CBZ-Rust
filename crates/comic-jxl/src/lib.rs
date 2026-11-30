//! JPEG XL con libjxl, la implementación de referencia, enlazada estáticamente.
//!
//! Lo que hace falta para guardar cómics comprimidos y leerlos:
//! - [`transcodificar_jpeg`]: un JPEG pasa a JXL sin perder nada y ocupando un 20 %
//!   menos; el JXL guarda lo necesario para devolver el JPEG original byte a byte.
//! - [`reconstruir_jpeg`]: el camino de vuelta.
//! - [`codificar_pixeles`]: para páginas que no son JPEG (PNG...), JXL sin pérdida.
//! - [`decodificar`]: cualquier JXL a píxeles RGBA, para verlo.
//!
//! Se eligió libjxl y no un decodificador en Rust porque es el único que reconstruye
//! el JPEG exacto en todos los casos (jxl-oxide 0.12 duplicaba un byte en los
//! comentarios del JPEG) y porque decodifica más rápido.
//!
//! Compilar este crate construye libjxl (C++) con cmake: la primera vez tarda unos
//! minutos y hace falta tener `cmake` instalado.

use std::fmt;
use std::os::raw::c_int;

mod ffi {
    use std::os::raw::c_int;

    extern "C" {
        pub fn cj_liberar(p: *mut u8);
        pub fn cj_transcodificar_jpeg(
            jpeg: *const u8,
            n: usize,
            esfuerzo: c_int,
            salida: *mut *mut u8,
            salida_n: *mut usize,
        ) -> c_int;
        pub fn cj_codificar_pixeles(
            pixeles: *const u8,
            ancho: u32,
            alto: u32,
            canales: u32,
            esfuerzo: c_int,
            salida: *mut *mut u8,
            salida_n: *mut usize,
        ) -> c_int;
        pub fn cj_decodificar(
            jxl: *const u8,
            n: usize,
            rgba: *mut *mut u8,
            ancho: *mut u32,
            alto: *mut u32,
        ) -> c_int;
        pub fn cj_reconstruir_jpeg(
            jxl: *const u8,
            n: usize,
            jpeg: *mut *mut u8,
            jpeg_n: *mut usize,
        ) -> c_int;
    }
}

/// Por qué no se pudo codificar o decodificar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallo {
    SinMemoria,
    /// Los bytes no son un JPEG o JXL válido (o están cortados).
    EntradaInvalida,
    /// El JXL no lleva los datos para reconstruir un JPEG: no viene de uno.
    SinJpeg,
    Interno,
}

impl fmt::Display for Fallo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Fallo::SinMemoria => "sin memoria",
            Fallo::EntradaInvalida => "los datos no son válidos",
            Fallo::SinJpeg => "el JXL no viene de un JPEG",
            Fallo::Interno => "fallo interno de libjxl",
        })
    }
}

impl std::error::Error for Fallo {}

fn fallo(codigo: c_int) -> Fallo {
    match codigo {
        1 => Fallo::SinMemoria,
        2 => Fallo::EntradaInvalida,
        3 => Fallo::SinJpeg,
        _ => Fallo::Interno,
    }
}

/// Esfuerzo de compresión, de 1 (rápido) a 9 (lento). Con 7, un JPEG de una página
/// tarda unos 0,2 s; el 9 tarda diez veces más para ganar menos de un 1 %.
pub const ESFUERZO_NORMAL: u8 = 7;

/// Copia el bloque devuelto por C a un `Vec` y lo libera.
///
/// # Safety
/// `p` tiene que venir del puente en C (o ser nulo) y `n` ser su tamaño.
unsafe fn recoger(p: *mut u8, n: usize) -> Vec<u8> {
    if p.is_null() {
        return Vec::new();
    }
    let datos = std::slice::from_raw_parts(p, n).to_vec();
    ffi::cj_liberar(p);
    datos
}

/// Convierte un JPEG en JXL sin perder nada: los píxeles son exactamente los mismos y
/// [`reconstruir_jpeg`] devuelve los bytes originales.
pub fn transcodificar_jpeg(jpeg: &[u8], esfuerzo: u8) -> Result<Vec<u8>, Fallo> {
    let mut salida: *mut u8 = std::ptr::null_mut();
    let mut n = 0usize;
    // SAFETY: se pasan un búfer válido y punteros a locales; C escribe en ellos.
    let codigo = unsafe {
        ffi::cj_transcodificar_jpeg(
            jpeg.as_ptr(),
            jpeg.len(),
            esfuerzo.clamp(1, 9) as c_int,
            &mut salida,
            &mut n,
        )
    };
    if codigo != 0 {
        return Err(fallo(codigo));
    }
    // SAFETY: C ha devuelto un bloque de `n` bytes reservado con malloc.
    Ok(unsafe { recoger(salida, n) })
}

/// Devuelve el JPEG original de un JXL hecho con [`transcodificar_jpeg`].
pub fn reconstruir_jpeg(jxl: &[u8]) -> Result<Vec<u8>, Fallo> {
    let mut salida: *mut u8 = std::ptr::null_mut();
    let mut n = 0usize;
    // SAFETY: como en `transcodificar_jpeg`.
    let codigo = unsafe { ffi::cj_reconstruir_jpeg(jxl.as_ptr(), jxl.len(), &mut salida, &mut n) };
    if codigo != 0 {
        return Err(fallo(codigo));
    }
    // SAFETY: bloque de `n` bytes reservado con malloc.
    Ok(unsafe { recoger(salida, n) })
}

/// Codifica píxeles de 8 bits en sRGB sin pérdida. `canales` es 1 (gris), 2 (gris y
/// alfa), 3 (RGB) o 4 (RGBA); `pixeles` lleva `ancho * alto * canales` bytes.
pub fn codificar_pixeles(
    pixeles: &[u8],
    ancho: u32,
    alto: u32,
    canales: u32,
    esfuerzo: u8,
) -> Result<Vec<u8>, Fallo> {
    if pixeles.len() != ancho as usize * alto as usize * canales as usize {
        return Err(Fallo::EntradaInvalida);
    }
    let mut salida: *mut u8 = std::ptr::null_mut();
    let mut n = 0usize;
    // SAFETY: el tamaño del búfer se ha comprobado arriba.
    let codigo = unsafe {
        ffi::cj_codificar_pixeles(
            pixeles.as_ptr(),
            ancho,
            alto,
            canales,
            esfuerzo.clamp(1, 9) as c_int,
            &mut salida,
            &mut n,
        )
    };
    if codigo != 0 {
        return Err(fallo(codigo));
    }
    // SAFETY: bloque de `n` bytes reservado con malloc.
    Ok(unsafe { recoger(salida, n) })
}

/// Una imagen decodificada: RGBA de 8 bits, `ancho * alto * 4` bytes, fila a fila.
pub struct Decodificada {
    pub ancho: u32,
    pub alto: u32,
    pub rgba: Vec<u8>,
}

/// Decodifica un JXL (la primera imagen, si fuera una animación) a RGBA de 8 bits.
pub fn decodificar(jxl: &[u8]) -> Result<Decodificada, Fallo> {
    let mut rgba: *mut u8 = std::ptr::null_mut();
    let (mut ancho, mut alto) = (0u32, 0u32);
    // SAFETY: como en `transcodificar_jpeg`.
    let codigo =
        unsafe { ffi::cj_decodificar(jxl.as_ptr(), jxl.len(), &mut rgba, &mut ancho, &mut alto) };
    if codigo != 0 {
        return Err(fallo(codigo));
    }
    let n = ancho as usize * alto as usize * 4;
    // SAFETY: C ha reservado exactamente `ancho * alto * 4` bytes.
    let rgba = unsafe { recoger(rgba, n) };
    Ok(Decodificada { ancho, alto, rgba })
}

/// Dice si unos bytes son un JXL: codestream suelto o dentro del contenedor ISOBMFF.
pub fn es_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0x0a]) || bytes.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un JPEG pequeño con un degradado, codificado con `image`.
    fn jpeg_de_prueba() -> Vec<u8> {
        let (ancho, alto) = (48u32, 32u32);
        let rgb: Vec<u8> = (0..alto)
            .flat_map(|y| (0..ancho).flat_map(move |x| [(x * 5) as u8, (y * 7) as u8, 128]))
            .collect();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
            .encode(&rgb, ancho, alto, image::ExtendedColorType::Rgb8)
            .unwrap();
        bytes
    }

    #[test]
    fn un_jpeg_va_y_vuelve_byte_a_byte() {
        let jpeg = jpeg_de_prueba();
        let jxl = transcodificar_jpeg(&jpeg, ESFUERZO_NORMAL).unwrap();
        assert!(es_jxl(&jxl));
        assert_eq!(reconstruir_jpeg(&jxl).unwrap(), jpeg);
    }

    #[test]
    fn el_jxl_de_un_jpeg_se_decodifica_igual_que_el_jpeg() {
        let jpeg = jpeg_de_prueba();
        let jxl = transcodificar_jpeg(&jpeg, ESFUERZO_NORMAL).unwrap();
        let nuestra = decodificar(&jxl).unwrap();
        let referencia = image::load_from_memory(&jpeg).unwrap().to_rgba8();
        assert_eq!((nuestra.ancho, nuestra.alto), referencia.dimensions());
        // Cada decodificador JPEG interpola el color a su manera: en los bordes puede
        // haber diferencias de varios niveles, pero de media casi ninguna.
        let diferencias: Vec<u8> = nuestra
            .rgba
            .iter()
            .zip(referencia.as_raw())
            .map(|(a, b)| a.abs_diff(*b))
            .collect();
        let media = diferencias.iter().map(|&d| d as f64).sum::<f64>() / diferencias.len() as f64;
        assert!(media < 1.0, "diferencia media {media}");
        assert!(diferencias.iter().all(|&d| d < 32));
    }

    #[test]
    fn los_pixeles_van_y_vuelven_exactos() {
        let (ancho, alto) = (20u32, 10u32);
        let gris: Vec<u8> = (0..ancho * alto).map(|i| (i * 3 % 256) as u8).collect();
        let jxl = codificar_pixeles(&gris, ancho, alto, 1, ESFUERZO_NORMAL).unwrap();
        let vuelta = decodificar(&jxl).unwrap();
        assert_eq!((vuelta.ancho, vuelta.alto), (ancho, alto));
        for (i, &g) in gris.iter().enumerate() {
            assert_eq!(&vuelta.rgba[i * 4..i * 4 + 4], &[g, g, g, 255]);
        }
        assert_eq!(reconstruir_jpeg(&jxl), Err(Fallo::SinJpeg));
    }

    #[test]
    fn rechaza_basura() {
        assert_eq!(
            transcodificar_jpeg(b"no es un jpeg", 7),
            Err(Fallo::EntradaInvalida)
        );
        assert_eq!(
            decodificar(b"no es un jxl").err(),
            Some(Fallo::EntradaInvalida)
        );
        assert!(!es_jxl(b"\xff\xd8\xff"));
    }
}
