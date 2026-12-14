//! JPEG progresivos: leerlos hasta sus coeficientes y volver a escribirlos exactamente
//! igual, byte a byte.
//!
//! Un progresivo manda la imagen en varios escaneos: primero lo grueso (DC y unas pocas
//! frecuencias, a media precisión) y luego, por pasadas, los bits que faltan. Aquí se
//! leen todos los escaneos y se juntan en los coeficientes finales de cada bloque (que
//! son lo que se comprime de verdad). El resto del archivo (cabecera, tablas, cabeceras
//! de escaneo, cola) se guarda tal cual en el "esqueleto", sin los datos entrópicos.
//!
//! Para rehacer el archivo se vuelve a codificar cada escaneo a partir de los
//! coeficientes, con las mismas tablas de Huffman que tenía en ese momento, imitando al
//! codificador de libjpeg (`jcphuff.c`): cuándo se vacía la cuenta de bloques vacíos
//! (EOBRUN) y los bits de corrección del refinado de AC. Antes de aceptar una página
//! se comprueba que la vuelta da los mismos bytes; si no, la página no se trata aquí.

use crate::jpeg::{categoria, extender, Componente, Escritor, Huffman, Lector};

/// La cuenta de bloques vacíos (EOBRUN) se vacía al llegar a este valor.
const EOBRUN_MAX: u32 = 0x7FFF;
/// El búfer de bits de corrección de libjpeg (`MAX_CORR_BITS`) y el tamaño de un bloque.
const MAX_BITS_CORRECCION: usize = 1000;
const COEF_BLOQUE: usize = 64;

/// El marco de la imagen: ancho, alto y, por canal, (identificador, h, v, tabla de
/// cuantización).
struct Marco {
    ancho: usize,
    alto: usize,
    comps: Vec<(u8, usize, usize, usize)>,
}

/// Un canal dentro de un escaneo: su índice en la imagen y sus tablas de Huffman.
struct CompEscaneo {
    c: usize,
    td: usize,
    ta: usize,
}

/// Un escaneo: qué canales y qué frecuencias y bits lleva, y con qué tablas se codificó.
struct Escaneo {
    /// Dónde van sus datos entrópicos dentro del esqueleto (justo tras su cabecera).
    posicion: usize,
    comps: Vec<CompEscaneo>,
    /// Selección espectral (primer y último coeficiente, en zigzag).
    ss: usize,
    se: usize,
    /// Aproximación sucesiva: bit anterior (0: primer escaneo del coeficiente) y bit actual.
    ah: u32,
    al: u32,
    /// Cada cuántas MCU hay un marcador de reinicio (0: ninguno).
    reinicio: usize,
    /// Las tablas vigentes al empezar el escaneo (solo las que usa).
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
}

/// Cómo se reparten los bloques de los canales.
struct Geometria {
    /// MCU a lo ancho y a lo alto en los escaneos entrelazados.
    mcux: usize,
    mcuy: usize,
    /// Bloques reales de cada canal (sin el relleno hasta la MCU), a lo ancho y a lo alto.
    reales: Vec<(usize, usize)>,
}

/// Un JPEG progresivo con sus coeficientes finales, más el esqueleto y la lista de escaneos
/// con los que se vuelve a escribir igual que venía.
pub struct Progresivo {
    /// Los canales, con los coeficientes finales (`bw * bh * 64` por canal).
    pub componentes: Vec<Componente>,
    esqueleto: Vec<u8>,
    escaneos: Vec<Escaneo>,
    geo: Geometria,
}

impl Progresivo {
    /// Lee todos los escaneos hasta los coeficientes finales y comprueba que
    /// `codificar()` devuelve exactamente `bytes`; si no, Err.
    pub fn analizar(bytes: &[u8]) -> Result<Progresivo, String> {
        let progresivo = leer(bytes, true)?;
        let rehecho = progresivo.codificar()?;
        if rehecho != bytes {
            let dif = rehecho
                .iter()
                .zip(bytes)
                .position(|(a, b)| a != b)
                .unwrap_or(rehecho.len().min(bytes.len()));
            return Err(format!(
                "no se rehace exacto (difiere en el byte {dif}; {} bytes rehechos de {})",
                rehecho.len(),
                bytes.len()
            ));
        }
        Ok(progresivo)
    }

    /// Los bytes del archivo sin los datos entrópicos (cabecera, tablas, SOS, marcadores
    /// entre escaneos, cola tras EOI...): con esto y los coeficientes se rehace todo.
    pub fn esqueleto(&self) -> &[u8] {
        &self.esqueleto
    }

    /// Prepara la estructura desde un esqueleto, con todos los coeficientes a cero.
    pub fn desde_esqueleto(esqueleto: &[u8]) -> Result<Progresivo, String> {
        leer(esqueleto, false)
    }

    /// El archivo completo a partir del esqueleto y los coeficientes actuales.
    pub fn codificar(&self) -> Result<Vec<u8>, String> {
        let mut salida = Vec::with_capacity(self.esqueleto.len() * 2);
        let mut previo = 0;
        for escaneo in &self.escaneos {
            salida.extend_from_slice(&self.esqueleto[previo..escaneo.posicion]);
            salida.extend_from_slice(&self.codificar_escaneo(escaneo)?);
            previo = escaneo.posicion;
        }
        salida.extend_from_slice(&self.esqueleto[previo..]);
        Ok(salida)
    }

    fn codificar_escaneo(&self, esc: &Escaneo) -> Result<Vec<u8>, String> {
        let (orden, por_mcu) = orden_bloques(&self.componentes, &self.geo, esc);
        let mut cod = Codificador {
            e: Escritor {
                salida: Vec::new(),
                acum: 0,
                n: 0,
            },
            ac: None,
            eobrun: 0,
            be: Vec::new(),
            br: Vec::new(),
        };
        if esc.ss > 0 {
            let ta = esc.comps[0].ta;
            cod.ac = Some(esc.ac[ta].as_ref().ok_or("falta tabla AC")?);
        }
        let mut pred = vec![0i32; esc.comps.len()];
        let mut rst = 0u8;
        for m in 0..orden.len() / por_mcu {
            if esc.reinicio > 0 && m > 0 && m % esc.reinicio == 0 {
                cod.vaciar_eobrun()?;
                cod.e.alinear();
                cod.e.salida.extend([0xFF, 0xD0 + rst]);
                rst = (rst + 1) & 7;
                pred.fill(0);
            }
            for &(k, b) in &orden[m * por_mcu..(m + 1) * por_mcu] {
                let ce = &esc.comps[k];
                let bloque = &self.componentes[ce.c].coef[b * COEF_BLOQUE..(b + 1) * COEF_BLOQUE];
                if esc.ss == 0 {
                    if esc.ah == 0 {
                        let dc = esc.dc[ce.td].as_ref().ok_or("falta tabla DC")?;
                        let actual = (bloque[0] as i32) >> esc.al;
                        let (s, bits) = categoria(actual - pred[k]);
                        pred[k] = actual;
                        dc.escribir(&mut cod.e, s as u8)?;
                        cod.e.bits(bits, s);
                    } else {
                        cod.e.bits(((bloque[0] as i32 >> esc.al) & 1) as u32, 1);
                    }
                } else if esc.ah == 0 {
                    cod.ac_primero(bloque, esc.ss, esc.se, esc.al)?;
                } else {
                    cod.ac_refinado(bloque, esc.ss, esc.se, esc.al)?;
                }
            }
        }
        cod.vaciar_eobrun()?;
        cod.e.alinear();
        Ok(cod.e.salida)
    }
}

/// Codifica los escaneos como `jcphuff.c`.
struct Codificador<'a> {
    e: Escritor,
    /// La tabla AC del escaneo (solo en los de AC).
    ac: Option<&'a Huffman>,
    /// Bloques vacíos seguidos pendientes de escribir.
    eobrun: u32,
    /// Bits de corrección pendientes (van tras el código de EOBRUN).
    be: Vec<u8>,
    /// Bits de corrección del bloque actual.
    br: Vec<u8>,
}

impl Codificador<'_> {
    /// Escribe la cuenta de bloques vacíos pendiente y, detrás, los bits de corrección
    /// que arrastra.
    fn vaciar_eobrun(&mut self) -> Result<(), String> {
        if self.eobrun == 0 {
            return Ok(());
        }
        let ac = self.ac.ok_or("falta tabla AC")?;
        let nbits = 31 - self.eobrun.leading_zeros();
        ac.escribir(&mut self.e, (nbits << 4) as u8)?;
        if nbits > 0 {
            self.e.bits(self.eobrun & ((1 << nbits) - 1), nbits);
        }
        self.eobrun = 0;
        for &b in &self.be {
            self.e.bits(b as u32, 1);
        }
        self.be.clear();
        Ok(())
    }

    /// Escribe los bits de corrección del bloque (los de `br`) y los olvida.
    fn vaciar_correccion(&mut self) {
        for &b in &self.br {
            self.e.bits(b as u32, 1);
        }
        self.br.clear();
    }

    /// Primera pasada de AC de un bloque (`encode_mcu_AC_first`).
    fn ac_primero(&mut self, bloque: &[i16], ss: usize, se: usize, al: u32) -> Result<(), String> {
        let ac = self.ac.ok_or("falta tabla AC")?;
        let mut corrida = 0u32;
        for &v in &bloque[ss..=se] {
            let m = (v as i32).unsigned_abs() >> al;
            if m == 0 {
                corrida += 1;
                continue;
            }
            let (s, bits) = categoria(if v < 0 { -(m as i32) } else { m as i32 });
            self.vaciar_eobrun()?;
            while corrida > 15 {
                ac.escribir(&mut self.e, 0xF0)?;
                corrida -= 16;
            }
            ac.escribir(&mut self.e, ((corrida << 4) | s) as u8)?;
            self.e.bits(bits, s);
            corrida = 0;
        }
        if corrida > 0 {
            self.eobrun += 1;
            if self.eobrun == EOBRUN_MAX {
                self.vaciar_eobrun()?;
            }
        }
        Ok(())
    }

    /// Pasada de refinado de AC de un bloque (`encode_mcu_AC_refine`).
    fn ac_refinado(&mut self, bloque: &[i16], ss: usize, se: usize, al: u32) -> Result<(), String> {
        let ac = self.ac.ok_or("falta tabla AC")?;
        // Valores absolutos ya desplazados y posición del último que pasa a ser no cero.
        let mut absolutos = [0u32; COEF_BLOQUE];
        let mut eob = 0usize;
        for k in ss..=se {
            let t = (bloque[k] as i32).unsigned_abs() >> al;
            absolutos[k] = t;
            if t == 1 {
                eob = k;
            }
        }
        let mut corrida = 0u32;
        self.br.clear();
        for k in ss..=se {
            let t = absolutos[k];
            if t == 0 {
                corrida += 1;
                continue;
            }
            // Los ZRL necesarios, salvo los que caben en el EOB final.
            while corrida > 15 && k <= eob {
                self.vaciar_eobrun()?;
                ac.escribir(&mut self.e, 0xF0)?;
                corrida -= 16;
                self.vaciar_correccion();
            }
            // Ya era no cero: solo hace falta su bit de corrección.
            if t > 1 {
                self.br.push((t & 1) as u8);
                continue;
            }
            // Pasa a ser no cero.
            self.vaciar_eobrun()?;
            ac.escribir(&mut self.e, ((corrida << 4) | 1) as u8)?;
            self.e.bits(u32::from(bloque[k] >= 0), 1);
            self.vaciar_correccion();
            corrida = 0;
        }
        if corrida > 0 || !self.br.is_empty() {
            self.eobrun += 1;
            self.be.append(&mut self.br);
            // Se fuerza la salida si el contador o el búfer de corrección pueden
            // desbordarse en el bloque siguiente.
            if self.eobrun == EOBRUN_MAX || self.be.len() > MAX_BITS_CORRECCION - COEF_BLOQUE + 1 {
                self.vaciar_eobrun()?;
            }
        }
        Ok(())
    }
}

/// Orden de los bloques en los datos de un escaneo: (canal dentro del escaneo, bloque)
/// y cuántos van por MCU.
fn orden_bloques(
    componentes: &[Componente],
    geo: &Geometria,
    esc: &Escaneo,
) -> (Vec<(usize, usize)>, usize) {
    let mut orden = Vec::new();
    if esc.comps.len() > 1 {
        let por_mcu = esc
            .comps
            .iter()
            .map(|ce| componentes[ce.c].h * componentes[ce.c].v)
            .sum();
        for my in 0..geo.mcuy {
            for mx in 0..geo.mcux {
                for (k, ce) in esc.comps.iter().enumerate() {
                    let comp = &componentes[ce.c];
                    for v in 0..comp.v {
                        for h in 0..comp.h {
                            orden.push((k, (my * comp.v + v) * comp.bw + mx * comp.h + h));
                        }
                    }
                }
            }
        }
        (orden, por_mcu)
    } else {
        // Un solo canal: sus bloques reales, sin rellenar hasta la MCU.
        let c = esc.comps[0].c;
        let (ancho, alto) = geo.reales[c];
        for fila in 0..alto {
            for col in 0..ancho {
                orden.push((0, fila * componentes[c].bw + col));
            }
        }
        (orden, 1)
    }
}

/// Descodifica un escaneo sobre los coeficientes. Devuelve dónde acaban sus datos.
fn descodificar_escaneo(
    componentes: &mut [Componente],
    geo: &Geometria,
    esc: &Escaneo,
    bytes: &[u8],
    inicio: usize,
) -> Result<usize, String> {
    let (orden, por_mcu) = orden_bloques(componentes, geo, esc);
    let mut lector = Lector {
        datos: bytes,
        pos: inicio,
        acum: 0,
        n: 0,
    };
    let mut pred = vec![0i32; esc.comps.len()];
    let mut eobrun = 0u32;
    let mut rst = 0u8;
    for m in 0..orden.len() / por_mcu {
        if esc.reinicio > 0 && m > 0 && m % esc.reinicio == 0 {
            if eobrun > 0 {
                return Err("bloques vacíos sin cerrar en un reinicio".into());
            }
            lector.alinear();
            lector.reinicio(rst)?;
            rst = (rst + 1) & 7;
            pred.fill(0);
        }
        for &(k, b) in &orden[m * por_mcu..(m + 1) * por_mcu] {
            let ce = &esc.comps[k];
            let bloque = &mut componentes[ce.c].coef[b * COEF_BLOQUE..(b + 1) * COEF_BLOQUE];
            if esc.ss == 0 {
                if esc.ah == 0 {
                    let dc = esc.dc[ce.td].as_ref().ok_or("falta tabla DC")?;
                    let s = dc.leer(&mut lector)? as u32;
                    if s > 11 {
                        return Err("DC fuera de rango".into());
                    }
                    pred[k] += extender(lector.bits(s)?, s);
                    bloque[0] = (pred[k] << esc.al) as i16;
                } else if lector.bit()? == 1 {
                    bloque[0] |= (1i32 << esc.al) as i16;
                }
            } else {
                let ac = esc.ac[ce.ta].as_ref().ok_or("falta tabla AC")?;
                if esc.ah == 0 {
                    leer_ac_primero(&mut lector, bloque, esc, ac, &mut eobrun)?;
                } else {
                    leer_ac_refinado(&mut lector, bloque, esc, ac, &mut eobrun)?;
                }
            }
        }
    }
    if eobrun > 0 {
        return Err("bloques vacíos sin cerrar al final del escaneo".into());
    }
    lector.alinear();
    Ok(lector.pos)
}

fn leer_ac_primero(
    lector: &mut Lector,
    bloque: &mut [i16],
    esc: &Escaneo,
    ac: &Huffman,
    eobrun: &mut u32,
) -> Result<(), String> {
    if *eobrun > 0 {
        *eobrun -= 1;
        return Ok(());
    }
    let mut k = esc.ss;
    while k <= esc.se {
        let rs = ac.leer(lector)?;
        let (r, s) = ((rs >> 4) as u32, (rs & 15) as u32);
        if s != 0 {
            k += r as usize;
            if k > esc.se || s > 10 {
                return Err("coeficiente fuera de la banda".into());
            }
            bloque[k] = (extender(lector.bits(s)?, s) << esc.al) as i16;
            k += 1;
        } else if r == 15 {
            k += 16;
        } else {
            *eobrun = 1 << r;
            if r > 0 {
                *eobrun += lector.bits(r)?;
            }
            *eobrun -= 1;
            break;
        }
    }
    Ok(())
}

/// Suma el bit de corrección que toque a un coeficiente que ya era no cero.
fn corregir(lector: &mut Lector, coef: &mut i16, p1: i16) -> Result<(), String> {
    if lector.bit()? == 1 && (*coef as i32).abs() & p1 as i32 == 0 {
        *coef += if *coef >= 0 { p1 } else { -p1 };
    }
    Ok(())
}

fn leer_ac_refinado(
    lector: &mut Lector,
    bloque: &mut [i16],
    esc: &Escaneo,
    ac: &Huffman,
    eobrun: &mut u32,
) -> Result<(), String> {
    let p1 = 1i16 << esc.al;
    let mut k = esc.ss;
    if *eobrun == 0 {
        while k <= esc.se {
            let rs = ac.leer(lector)?;
            let (mut r, s) = ((rs >> 4) as i32, rs & 15);
            let mut nuevo = 0i16;
            if s != 0 {
                if s != 1 {
                    return Err("refinado con símbolo no válido".into());
                }
                nuevo = if lector.bit()? == 1 { p1 } else { -p1 };
            } else if r != 15 {
                *eobrun = 1 << r;
                if r > 0 {
                    *eobrun += lector.bits(r as u32)?;
                }
                break;
            }
            // Avanza sobre los que ya eran no cero (con su bit de corrección) y sobre
            // `r` ceros, hasta el cero que pasa a ser no cero.
            while k <= esc.se {
                if bloque[k] != 0 {
                    corregir(lector, &mut bloque[k], p1)?;
                } else {
                    r -= 1;
                    if r < 0 {
                        break;
                    }
                }
                k += 1;
            }
            if nuevo != 0 {
                if k > esc.se {
                    return Err("coeficiente fuera de la banda".into());
                }
                bloque[k] = nuevo;
            }
            k += 1;
        }
    }
    if *eobrun > 0 {
        // Lo que queda del bloque tras el fin de banda: solo bits de corrección.
        while k <= esc.se {
            if bloque[k] != 0 {
                corregir(lector, &mut bloque[k], p1)?;
            }
            k += 1;
        }
        *eobrun -= 1;
    }
    Ok(())
}

/// Lee los marcadores del archivo (o del esqueleto, si `con_datos` es falso: entonces
/// no hay datos entrópicos tras las cabeceras de escaneo). Con datos, los descodifica.
fn leer(bytes: &[u8], con_datos: bool) -> Result<Progresivo, String> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err("no es un JPEG".into());
    }
    let mut dc: [Option<Huffman>; 4] = Default::default();
    let mut ac: [Option<Huffman>; 4] = Default::default();
    let mut cuant: [Option<[i32; 64]>; 4] = [None; 4];
    let mut reinicio = 0usize;
    let mut marco: Option<Marco> = None;
    let mut estructura: Option<(Vec<Componente>, Geometria)> = None;
    let mut escaneos: Vec<Escaneo> = Vec::new();
    let mut esqueleto = bytes[..2].to_vec();

    let mut i = 2usize;
    loop {
        // Lo que no sea un marcador (o el final de la imagen) es la cola.
        if bytes.get(i) != Some(&0xFF) {
            break;
        }
        let Some(&marcador) = bytes.get(i + 1) else {
            break;
        };
        if marcador == 0xD9 {
            break;
        }
        if marcador == 0xD8
            || marcador == 0x01
            || marcador == 0x00
            || marcador == 0xFF
            || (0xD0..=0xD7).contains(&marcador)
        {
            return Err("marcador inesperado".into());
        }
        let largo = match (bytes.get(i + 2), bytes.get(i + 3)) {
            (Some(&a), Some(&b)) => u16::from_be_bytes([a, b]) as usize,
            _ => return Err("cabecera cortada".into()),
        };
        if largo < 2 || i + 2 + largo > bytes.len() {
            return Err("segmento cortado".into());
        }
        let s = &bytes[i + 4..i + 2 + largo];
        let fin_segmento = i + 2 + largo;
        esqueleto.extend_from_slice(&bytes[i..fin_segmento]);
        let mut siguiente = fin_segmento;
        match marcador {
            0xC2 => {
                if marco.is_some() {
                    return Err("dos marcos en un archivo".into());
                }
                marco = Some(leer_marco(s)?);
            }
            0xC0 | 0xC1 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err("no es un JPEG progresivo de Huffman".into());
            }
            0xC4 => leer_huffman(s, &mut dc, &mut ac)?,
            0xDB => leer_cuantizacion(s, &mut cuant)?,
            0xDD => {
                if s.len() < 2 {
                    return Err("DRI no válido".into());
                }
                reinicio = u16::from_be_bytes([s[0], s[1]]) as usize;
            }
            0xDA => {
                let marco = marco.as_ref().ok_or("SOS antes del marco")?;
                if estructura.is_none() {
                    estructura = Some(crear_estructura(marco, &cuant)?);
                }
                let (componentes, geo) = estructura.as_mut().ok_or("sin estructura")?;
                let esc = leer_sos(s, marco, esqueleto.len(), reinicio, &dc, &ac)?;
                if con_datos {
                    siguiente = descodificar_escaneo(componentes, geo, &esc, bytes, fin_segmento)?;
                }
                escaneos.push(esc);
            }
            _ => {}
        }
        i = siguiente;
    }
    esqueleto.extend_from_slice(&bytes[i..]);

    let (componentes, geo) = estructura.ok_or("JPEG sin escaneos")?;
    Ok(Progresivo {
        componentes,
        esqueleto,
        escaneos,
        geo,
    })
}

fn leer_marco(s: &[u8]) -> Result<Marco, String> {
    if s.len() < 6 || s[0] != 8 {
        return Err("solo JPEG de 8 bits".into());
    }
    let alto = u16::from_be_bytes([s[1], s[2]]) as usize;
    let ancho = u16::from_be_bytes([s[3], s[4]]) as usize;
    let n = s[5] as usize;
    if alto == 0 || ancho == 0 || n == 0 || n > 4 || s.len() < 6 + 3 * n {
        return Err("marco no válido".into());
    }
    let comps: Vec<(u8, usize, usize, usize)> = (0..n)
        .map(|c| {
            let hv = s[7 + 3 * c];
            (
                s[6 + 3 * c],
                (hv >> 4) as usize,
                (hv & 15) as usize,
                (s[8 + 3 * c] & 3) as usize,
            )
        })
        .collect();
    if comps
        .iter()
        .any(|&(_, h, v, _)| !(1..=4).contains(&h) || !(1..=4).contains(&v))
    {
        return Err("muestreo no válido".into());
    }
    for (c, a) in comps.iter().enumerate() {
        if comps[..c].iter().any(|b| b.0 == a.0) {
            return Err("canales con el mismo identificador".into());
        }
    }
    Ok(Marco { ancho, alto, comps })
}

fn leer_huffman(
    s: &[u8],
    dc: &mut [Option<Huffman>; 4],
    ac: &mut [Option<Huffman>; 4],
) -> Result<(), String> {
    let mut j = 0;
    while j < s.len() {
        let clase = s[j] >> 4;
        let destino = (s[j] & 15) as usize;
        if clase > 1 || destino > 3 || j + 17 > s.len() {
            return Err("tabla de Huffman no válida".into());
        }
        let mut cuentas = [0u8; 16];
        cuentas.copy_from_slice(&s[j + 1..j + 17]);
        let total: usize = cuentas.iter().map(|&c| c as usize).sum();
        if j + 17 + total > s.len() {
            return Err("tabla de Huffman cortada".into());
        }
        let tabla = Huffman::nueva(&cuentas, s[j + 17..j + 17 + total].to_vec())?;
        if clase == 0 {
            dc[destino] = Some(tabla);
        } else {
            ac[destino] = Some(tabla);
        }
        j += 17 + total;
    }
    Ok(())
}

fn leer_cuantizacion(s: &[u8], cuant: &mut [Option<[i32; 64]>; 4]) -> Result<(), String> {
    let mut j = 0;
    while j < s.len() {
        let precision = s[j] >> 4;
        let destino = (s[j] & 3) as usize;
        let ancho = if precision == 0 { 1 } else { 2 };
        if j + 1 + 64 * ancho > s.len() {
            return Err("tabla de cuantización cortada".into());
        }
        let mut tabla = [0i32; 64];
        for (k, t) in tabla.iter_mut().enumerate() {
            let p = j + 1 + k * ancho;
            *t = if ancho == 1 {
                s[p] as i32
            } else {
                u16::from_be_bytes([s[p], s[p + 1]]) as i32
            };
        }
        cuant[destino] = Some(tabla);
        j += 1 + 64 * ancho;
    }
    Ok(())
}

/// Reserva los bloques de todos los canales, a cero, con las tablas de cuantización
/// vigentes en el primer escaneo.
fn crear_estructura(
    marco: &Marco,
    cuant: &[Option<[i32; 64]>; 4],
) -> Result<(Vec<Componente>, Geometria), String> {
    let hmax = marco.comps.iter().map(|c| c.1).max().unwrap_or(1);
    let vmax = marco.comps.iter().map(|c| c.2).max().unwrap_or(1);
    let entrelazado = marco.comps.len() > 1;
    let mcux = marco.ancho.div_ceil(8 * hmax);
    let mcuy = marco.alto.div_ceil(8 * vmax);

    let mut componentes = Vec::new();
    let mut reales = Vec::new();
    let mut total = 0usize;
    for &(_, h, v, tq) in &marco.comps {
        let mut tabla = cuant[tq].unwrap_or([1; 64]);
        // Un 0 no tiene sentido y rompería las predicciones.
        for t in tabla.iter_mut() {
            *t = (*t).max(1);
        }
        let real = (
            (marco.ancho * h).div_ceil(hmax).div_ceil(8),
            (marco.alto * v).div_ceil(vmax).div_ceil(8),
        );
        let (bw, bh) = if entrelazado {
            (mcux * h, mcuy * v)
        } else {
            real
        };
        total += bw * bh * COEF_BLOQUE;
        if total > 1 << 28 {
            return Err("imagen demasiado grande".into());
        }
        reales.push(real);
        componentes.push(Componente {
            cuant: tabla,
            h,
            v,
            td: 0,
            ta: 0,
            bw,
            bh,
            coef: vec![0; bw * bh * COEF_BLOQUE],
        });
    }
    Ok((componentes, Geometria { mcux, mcuy, reales }))
}

/// Lee la cabecera de un escaneo (`s` es el contenido del segmento SOS) y guarda las
/// tablas de Huffman que usa.
fn leer_sos(
    s: &[u8],
    marco: &Marco,
    posicion: usize,
    reinicio: usize,
    dc: &[Option<Huffman>; 4],
    ac: &[Option<Huffman>; 4],
) -> Result<Escaneo, String> {
    let n = *s.first().ok_or("SOS vacío")? as usize;
    if n == 0 || n > marco.comps.len() || s.len() != 1 + 2 * n + 3 {
        return Err("SOS no válido".into());
    }
    let mut comps: Vec<CompEscaneo> = Vec::new();
    for c in 0..n {
        let id = s[1 + 2 * c];
        let t = s[2 + 2 * c];
        let indice = marco
            .comps
            .iter()
            .position(|x| x.0 == id)
            .ok_or("canal desconocido en el escaneo")?;
        if comps.iter().any(|x| x.c == indice) {
            return Err("canal repetido en el escaneo".into());
        }
        comps.push(CompEscaneo {
            c: indice,
            td: (t >> 4) as usize,
            ta: (t & 15) as usize,
        });
    }
    let ss = s[1 + 2 * n] as usize;
    let se = s[2 + 2 * n] as usize;
    let ah = (s[3 + 2 * n] >> 4) as u32;
    let al = (s[3 + 2 * n] & 15) as u32;
    if al > 13 || ah > 13 || (ah != 0 && al + 1 != ah) {
        return Err("aproximación sucesiva no válida".into());
    }
    if ss == 0 {
        if se != 0 {
            return Err("escaneo de DC con más coeficientes".into());
        }
    } else if se < ss || se > 63 || n != 1 {
        return Err("escaneo de AC no válido".into());
    }

    let mut dc_usadas: [Option<Huffman>; 4] = Default::default();
    let mut ac_usadas: [Option<Huffman>; 4] = Default::default();
    for ce in &comps {
        if ss == 0 {
            if ah == 0 {
                if ce.td > 3 {
                    return Err("tabla DC no válida".into());
                }
                dc_usadas[ce.td] = Some(dc[ce.td].clone().ok_or("falta tabla DC")?);
            }
        } else {
            if ce.ta > 3 {
                return Err("tabla AC no válida".into());
            }
            ac_usadas[ce.ta] = Some(ac[ce.ta].clone().ok_or("falta tabla AC")?);
        }
    }
    Ok(Escaneo {
        posicion,
        comps,
        ss,
        se,
        ah,
        al,
        reinicio,
        dc: dc_usadas,
        ac: ac_usadas,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Un JPEG progresivo pequeño, para los tests del formato.
    pub(crate) fn jpeg_de_prueba() -> Vec<u8> {
        let p = Prueba {
            ancho: 50,
            alto: 37,
            canales: vec![(1, 0x11)],
            reinicio: 0,
            guion: guion_gris(),
            redefinir: false,
        };
        let mut origen = Progresivo::desde_esqueleto(&esqueleto_de(&p)).unwrap();
        rellenar(&mut origen, &mut Azar(3), false, false, false);
        origen.codificar().unwrap()
    }

    /// Un escaneo del guion: canales (índices), ss, se, ah, al.
    type Paso = (Vec<usize>, u8, u8, u8, u8);

    struct Prueba {
        ancho: u16,
        alto: u16,
        /// (identificador, h * 16 + v) de cada canal.
        canales: Vec<(u8, u8)>,
        reinicio: u16,
        guion: Vec<Paso>,
        /// Cambia el orden de los símbolos de las tablas en los escaneos impares.
        redefinir: bool,
    }

    fn segmento(marcador: u8, contenido: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, marcador];
        v.extend(((contenido.len() + 2) as u16).to_be_bytes());
        v.extend(contenido);
        v
    }

    /// Una tabla de Huffman con todos los símbolos (los de AC en dos longitudes).
    fn tabla_huffman(clase: u8, destino: u8, inversa: bool) -> Vec<u8> {
        let mut contenido = vec![(clase << 4) | destino];
        let mut cuentas = [0u8; 16];
        let mut valores: Vec<u8> = if clase == 0 {
            cuentas[4] = 16;
            (0..16).collect()
        } else {
            cuentas[8] = 128;
            cuentas[9] = 128;
            (0..=255).collect()
        };
        if inversa {
            valores.reverse();
        }
        contenido.extend(cuentas);
        contenido.extend(valores);
        segmento(0xC4, &contenido)
    }

    fn esqueleto_de(p: &Prueba) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8];
        let mut cuantizacion = vec![0u8];
        cuantizacion.extend([3u8; 64]);
        v.extend(segmento(0xDB, &cuantizacion));
        let mut marco = vec![8];
        marco.extend(p.alto.to_be_bytes());
        marco.extend(p.ancho.to_be_bytes());
        marco.push(p.canales.len() as u8);
        for &(id, hv) in &p.canales {
            marco.extend([id, hv, 0]);
        }
        v.extend(segmento(0xC2, &marco));
        if p.reinicio > 0 {
            v.extend(segmento(0xDD, &p.reinicio.to_be_bytes()));
        }
        for (n, (comps, ss, se, ah, al)) in p.guion.iter().enumerate() {
            let inversa = p.redefinir && n % 2 == 1;
            v.extend(tabla_huffman(0, 0, inversa));
            v.extend(tabla_huffman(1, 0, inversa));
            let mut sos = vec![comps.len() as u8];
            for &c in comps {
                sos.extend([p.canales[c].0, 0x00]);
            }
            sos.extend([*ss, *se, (ah << 4) | al]);
            v.extend(segmento(0xDA, &sos));
        }
        v.extend([0xFF, 0xD9]);
        v
    }

    /// El guion de `jpeg_simple_progression` de libjpeg para tres canales.
    fn guion_color() -> Vec<Paso> {
        vec![
            (vec![0, 1, 2], 0, 0, 0, 1),
            (vec![0], 1, 5, 0, 2),
            (vec![2], 1, 63, 0, 1),
            (vec![1], 1, 63, 0, 1),
            (vec![0], 6, 63, 0, 2),
            (vec![0], 1, 63, 2, 1),
            (vec![0, 1, 2], 0, 0, 1, 0),
            (vec![2], 1, 63, 1, 0),
            (vec![1], 1, 63, 1, 0),
            (vec![0], 1, 63, 1, 0),
        ]
    }

    fn guion_gris() -> Vec<Paso> {
        vec![
            (vec![0], 0, 0, 0, 1),
            (vec![0], 1, 5, 0, 2),
            (vec![0], 6, 63, 0, 2),
            (vec![0], 1, 63, 2, 1),
            (vec![0], 0, 0, 1, 0),
            (vec![0], 1, 63, 1, 0),
        ]
    }

    /// Un generador de números pseudoaleatorios sencillo.
    struct Azar(u64);

    impl Azar {
        fn siguiente(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        fn hasta(&mut self, n: u32) -> u32 {
            self.siguiente() % n
        }

        fn con_signo(&mut self, magnitud: u32) -> i16 {
            let m = (1 + self.hasta(magnitud)) as i16;
            if self.hasta(2) == 0 {
                m
            } else {
                -m
            }
        }
    }

    /// Rellena los coeficientes con bloques de todo tipo. `denso`: todos los bloques
    /// con muchos coeficientes grandes. `vacio`: ningún AC. `dc_relleno`: también DC
    /// en los bloques de relleno de los bordes.
    fn rellenar(p: &mut Progresivo, azar: &mut Azar, denso: bool, vacio: bool, dc_relleno: bool) {
        for (c, comp) in p.componentes.iter_mut().enumerate() {
            let (ancho_real, alto_real) = p.geo.reales[c];
            for b in 0..comp.bw * comp.bh {
                let (fila, col) = (b / comp.bw, b % comp.bw);
                let real = col < ancho_real && fila < alto_real;
                let bloque = &mut comp.coef[b * 64..(b + 1) * 64];
                if real || dc_relleno {
                    bloque[0] = azar.hasta(2001) as i16 - 1000;
                }
                if !real || vacio {
                    continue;
                }
                let tipo = if denso { 2 } else { azar.hasta(10) };
                match tipo {
                    0..=3 => {}
                    4..=6 => {
                        for _ in 0..1 + azar.hasta(5) {
                            let k = 1 + azar.hasta(63) as usize;
                            let grande = azar.hasta(8) == 0;
                            bloque[k] = azar.con_signo(if grande { 1000 } else { 3 });
                        }
                    }
                    7 | 8 => {
                        for k in 1..64 {
                            if azar.hasta(100) < 70 {
                                let magnitud = if azar.hasta(6) == 0 { 200 } else { 9 };
                                bloque[k] = azar.con_signo(magnitud);
                            }
                        }
                    }
                    _ => {
                        // Solo frecuencias altas, con muchos ceros delante.
                        bloque[63] = azar.con_signo(5);
                        if azar.hasta(2) == 0 {
                            bloque[40] = azar.con_signo(2);
                        }
                    }
                }
            }
        }
    }

    fn probar(p: &Prueba, denso: bool, vacio: bool, dc_relleno: bool) {
        let esqueleto = esqueleto_de(p);
        let mut origen = Progresivo::desde_esqueleto(&esqueleto).unwrap();
        assert_eq!(origen.esqueleto(), esqueleto);
        rellenar(&mut origen, &mut Azar(7), denso, vacio, dc_relleno);
        let bytes = origen.codificar().unwrap();
        assert!(bytes.len() > esqueleto.len());
        let leido = Progresivo::analizar(&bytes).unwrap();
        assert_eq!(leido.esqueleto(), esqueleto);
        assert_eq!(leido.componentes.len(), origen.componentes.len());
        for (a, b) in leido.componentes.iter().zip(&origen.componentes) {
            assert!(a.coef == b.coef, "los coeficientes no coinciden");
            assert_eq!((a.bw, a.bh), (b.bw, b.bh));
        }
        assert_eq!(leido.codificar().unwrap(), bytes);
    }

    #[test]
    fn gris_con_bordes() {
        let p = Prueba {
            ancho: 61,
            alto: 37,
            canales: vec![(1, 0x11)],
            reinicio: 0,
            guion: guion_gris(),
            redefinir: false,
        };
        probar(&p, false, false, true);
    }

    #[test]
    fn color_420_con_reinicios_y_tablas_nuevas() {
        let p = Prueba {
            ancho: 75,
            alto: 41,
            canales: vec![(1, 0x22), (2, 0x11), (3, 0x11)],
            reinicio: 3,
            guion: guion_color(),
            redefinir: true,
        };
        probar(&p, false, false, true);
    }

    #[test]
    fn color_muestreo_raro_con_dc_aparte() {
        let mut guion = guion_color();
        // El DC de cada canal en su propio escaneo (no entrelazado), primero y refinado.
        guion.splice(
            0..1,
            [
                (vec![0], 0, 0, 0, 1),
                (vec![1], 0, 0, 0, 1),
                (vec![2], 0, 0, 0, 1),
            ],
        );
        let n = guion.iter().position(|g| g.1 == 0 && g.3 == 1).unwrap();
        guion.splice(
            n..n + 1,
            [
                (vec![0], 0, 0, 1, 0),
                (vec![1], 0, 0, 1, 0),
                (vec![2], 0, 0, 1, 0),
            ],
        );
        let p = Prueba {
            ancho: 37,
            alto: 29,
            canales: vec![(7, 0x21), (4, 0x11), (9, 0x12)],
            reinicio: 5,
            guion,
            redefinir: false,
        };
        probar(&p, false, false, false);
    }

    #[test]
    fn escaneo_entrelazado_de_dos_canales() {
        let p = Prueba {
            ancho: 50,
            alto: 50,
            canales: vec![(1, 0x22), (2, 0x11), (3, 0x11)],
            reinicio: 0,
            guion: vec![
                (vec![2, 0], 0, 0, 0, 0),
                (vec![1], 0, 0, 0, 0),
                (vec![0], 1, 63, 0, 0),
                (vec![1], 1, 63, 0, 0),
                (vec![2], 1, 63, 0, 0),
            ],
            redefinir: false,
        };
        probar(&p, false, false, true);
    }

    #[test]
    fn desbordes_de_bits_de_correccion() {
        // Muchos bloques seguidos que solo refinan coeficientes que ya eran no cero.
        let p = Prueba {
            ancho: 64,
            alto: 64,
            canales: vec![(1, 0x11)],
            reinicio: 0,
            guion: guion_gris(),
            redefinir: false,
        };
        probar(&p, true, false, true);
    }

    #[test]
    fn bloques_vacios_hasta_el_limite_del_contador() {
        // 40000 bloques sin AC: la cuenta de bloques vacíos se corta en 0x7FFF.
        let p = Prueba {
            ancho: 1600,
            alto: 1600,
            canales: vec![(1, 0x11)],
            reinicio: 0,
            guion: guion_gris(),
            redefinir: false,
        };
        probar(&p, false, true, true);
    }

    #[test]
    fn datos_dañados_o_distintos_dan_error() {
        let p = Prueba {
            ancho: 40,
            alto: 40,
            canales: vec![(1, 0x11)],
            reinicio: 0,
            guion: guion_gris(),
            redefinir: false,
        };
        let mut origen = Progresivo::desde_esqueleto(&esqueleto_de(&p)).unwrap();
        rellenar(&mut origen, &mut Azar(3), false, false, true);
        let bytes = origen.codificar().unwrap();
        assert!(Progresivo::analizar(&bytes[..bytes.len() / 2]).is_err());
        assert!(Progresivo::analizar(&[1, 2, 3]).is_err());
        assert!(Progresivo::analizar(&[]).is_err());
        // Un secuencial no es de este módulo.
        let mut secuencial = bytes.clone();
        let pos = secuencial
            .windows(2)
            .position(|w| w == [0xFF, 0xC2])
            .unwrap();
        secuencial[pos + 1] = 0xC0;
        assert!(Progresivo::analizar(&secuencial).is_err());
        // Una cola tras el final de la imagen se conserva.
        let mut con_cola = bytes.clone();
        con_cola.extend([1, 2, 3, 4]);
        let leido = Progresivo::analizar(&con_cola).unwrap();
        assert_eq!(leido.codificar().unwrap(), con_cola);
        // Un byte de más al principio de los datos de un escaneo no se puede rehacer.
        let pos = bytes.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        let largo = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        let mut con_basura = bytes.clone();
        con_basura.insert(pos + 2 + largo, 0x55);
        assert!(Progresivo::analizar(&con_basura).is_err());
    }
}
