//! Leer un JPEG secuencial (baseline) hasta sus coeficientes y volver a escribirlo
//! exactamente igual, byte a byte.
//!
//! Un JPEG es: una cabecera (tablas y datos), los datos de la imagen codificados con
//! Huffman y lo que venga detrás (el marcador final y, a veces, más cosas). La cabecera
//! y la cola se guardan tal cual; los datos de la imagen se descodifican a coeficientes,
//! que son lo que se comprime de verdad, y al restaurar se vuelven a codificar con las
//! mismas tablas. Antes de aceptar una página se comprueba que esa vuelta da los mismos
//! bytes; si no (codificadores raros, progresivos...), la página no se trata aquí.

/// Posición natural (fila * 8 + columna) de cada coeficiente en el orden en zigzag.
pub const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// El marco de la imagen: ancho, alto y, por canal, (identificador, h, v, tabla de
/// cuantización).
type Marco = (usize, usize, Vec<(u8, usize, usize, usize)>);

/// Una tabla de Huffman, para descodificar y para volver a codificar.
#[derive(Clone)]
pub(crate) struct Huffman {
    maxcode: [i32; 17],
    valptr: [i32; 17],
    mincode: [i32; 17],
    valores: Vec<u8>,
    codigo: [u16; 256],
    largo: [u8; 256],
}

impl Huffman {
    /// Construye la tabla canónica a partir de las cuentas por longitud y los símbolos
    /// (anexo C de la norma).
    pub(crate) fn nueva(cuentas: &[u8; 16], valores: Vec<u8>) -> Result<Huffman, String> {
        let mut tabla = Huffman {
            maxcode: [-1; 17],
            valptr: [0; 17],
            mincode: [0; 17],
            valores,
            codigo: [0; 256],
            largo: [0; 256],
        };
        let mut codigo: u32 = 0;
        let mut k = 0usize;
        for l in 1..=16 {
            let n = cuentas[l - 1] as usize;
            if n > 0 {
                tabla.valptr[l] = k as i32;
                tabla.mincode[l] = codigo as i32;
                for _ in 0..n {
                    let simbolo = *tabla.valores.get(k).ok_or("tabla de Huffman corta")? as usize;
                    if tabla.largo[simbolo] != 0 {
                        return Err("símbolo repetido en una tabla de Huffman".into());
                    }
                    tabla.codigo[simbolo] = codigo as u16;
                    tabla.largo[simbolo] = l as u8;
                    codigo += 1;
                    k += 1;
                }
                tabla.maxcode[l] = codigo as i32 - 1;
                if codigo > (1 << l) {
                    return Err("tabla de Huffman imposible".into());
                }
            }
            codigo <<= 1;
        }
        Ok(tabla)
    }

    /// Lee un símbolo con este código de Huffman.
    pub(crate) fn leer(&self, lector: &mut Lector) -> Result<u8, String> {
        let mut codigo = 0i32;
        for l in 1..=16 {
            codigo = (codigo << 1) | lector.bit()? as i32;
            if self.maxcode[l] >= 0 && codigo <= self.maxcode[l] {
                let i = self.valptr[l] + codigo - self.mincode[l];
                return self
                    .valores
                    .get(i as usize)
                    .copied()
                    .ok_or_else(|| "código de Huffman no válido".to_string());
            }
        }
        Err("código de Huffman no válido".into())
    }

    /// Escribe el código de Huffman de `simbolo`; falla si la tabla no lo tiene.
    pub(crate) fn escribir(&self, escritor: &mut Escritor, simbolo: u8) -> Result<(), String> {
        let largo = self.largo[simbolo as usize];
        if largo == 0 {
            return Err("símbolo sin código".into());
        }
        escritor.bits(self.codigo[simbolo as usize] as u32, largo as u32);
        Ok(())
    }
}

/// Un canal de color (o el único, en gris), con sus bloques de 8x8 coeficientes.
pub struct Componente {
    /// Tabla de cuantización, en orden zigzag (1 si el JPEG no la trae).
    pub cuant: [i32; 64],
    pub h: usize,
    pub v: usize,
    pub(crate) td: usize,
    pub(crate) ta: usize,
    /// Bloques a lo ancho y a lo alto, tal como van en los datos.
    pub bw: usize,
    pub bh: usize,
    /// `bw * bh * 64` coeficientes, bloque a bloque, cada uno en orden zigzag.
    pub coef: Vec<i16>,
}

/// Un JPEG secuencial descodificado hasta sus coeficientes, con lo necesario para volver a
/// escribirlo byte a byte.
pub struct Jpeg {
    /// Dónde empiezan los datos de la imagen: lo anterior es la cabecera.
    pub fin_cabecera: usize,
    pub componentes: Vec<Componente>,
    /// Cada cuántas MCU hay un marcador de reinicio (0: ninguno).
    reinicio: usize,
    /// Orden de los bloques en los datos: (componente, bloque) y cuántos van por MCU.
    orden: Vec<(usize, usize)>,
    por_mcu: usize,
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
}

impl Jpeg {
    /// Lee la cabecera (hasta el inicio de los datos de la imagen) y prepara los bloques,
    /// todos a cero.
    pub fn leer_cabecera(bytes: &[u8]) -> Result<Jpeg, String> {
        if !bytes.starts_with(&[0xFF, 0xD8]) {
            return Err("no es un JPEG".into());
        }
        let mut dc: [Option<Huffman>; 4] = Default::default();
        let mut ac: [Option<Huffman>; 4] = Default::default();
        let mut reinicio = 0usize;
        let mut cuant: [Option<[i32; 64]>; 4] = [None; 4];
        // (h, v, tabla de cuantización) de cada componente, con su identificador.
        let mut marco: Option<Marco> = None;

        let mut i = 2usize;
        loop {
            if bytes.get(i) != Some(&0xFF) {
                return Err("cabecera mal formada".into());
            }
            let marcador = *bytes.get(i + 1).ok_or("cabecera cortada")?;
            i += 2;
            if marcador == 0xD8 || marcador == 0x01 || (0xD0..=0xD7).contains(&marcador) {
                return Err("marcador inesperado en la cabecera".into());
            }
            if marcador == 0xD9 {
                return Err("JPEG sin imagen".into());
            }
            let largo = u16::from_be_bytes([
                *bytes.get(i).ok_or("cabecera cortada")?,
                *bytes.get(i + 1).ok_or("cabecera cortada")?,
            ]) as usize;
            if largo < 2 || i + largo > bytes.len() {
                return Err("segmento cortado".into());
            }
            let s = &bytes[i + 2..i + largo];
            match marcador {
                0xC0 | 0xC1 => {
                    if s.len() < 6 || s[0] != 8 {
                        return Err("solo JPEG de 8 bits".into());
                    }
                    let alto = u16::from_be_bytes([s[1], s[2]]) as usize;
                    let ancho = u16::from_be_bytes([s[3], s[4]]) as usize;
                    let n = s[5] as usize;
                    if alto == 0 || ancho == 0 || n == 0 || n > 4 || s.len() < 6 + 3 * n {
                        return Err("marco no válido".into());
                    }
                    let comps = (0..n)
                        .map(|c| {
                            let hv = s[7 + 3 * c];
                            (
                                s[6 + 3 * c],
                                (hv >> 4) as usize,
                                (hv & 15) as usize,
                                (s[8 + 3 * c] & 3) as usize,
                            )
                        })
                        .collect::<Vec<_>>();
                    if comps
                        .iter()
                        .any(|&(_, h, v, _)| !(1..=4).contains(&h) || !(1..=4).contains(&v))
                    {
                        return Err("muestreo no válido".into());
                    }
                    marco = Some((ancho, alto, comps));
                }
                0xC2 => return Err("JPEG progresivo".into()),
                0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                    return Err("tipo de JPEG no admitido".into())
                }
                0xC4 => {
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
                        let valores = s[j + 17..j + 17 + total].to_vec();
                        let tabla = Huffman::nueva(&cuentas, valores)?;
                        if clase == 0 {
                            dc[destino] = Some(tabla);
                        } else {
                            ac[destino] = Some(tabla);
                        }
                        j += 17 + total;
                    }
                }
                0xDB => {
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
                }
                0xDD => {
                    if s.len() < 2 {
                        return Err("DRI no válido".into());
                    }
                    reinicio = u16::from_be_bytes([s[0], s[1]]) as usize;
                }
                0xDA => {
                    let (ancho, alto, comps) = marco.ok_or("SOS antes del marco")?;
                    let n = *s.first().ok_or("SOS vacío")? as usize;
                    if n != comps.len() || s.len() < 1 + 2 * n + 3 {
                        return Err("escaneo con parte de los canales (varios escaneos)".into());
                    }
                    let (ss, se, ahal) = (s[1 + 2 * n], s[2 + 2 * n], s[3 + 2 * n]);
                    if ss != 0 || se != 63 || ahal != 0 {
                        return Err("escaneo no secuencial".into());
                    }
                    let mut tablas = Vec::new();
                    for (c, comp) in comps.iter().enumerate() {
                        let id = s[1 + 2 * c];
                        if comp.0 != id {
                            return Err("canales del escaneo en otro orden".into());
                        }
                        let t = s[2 + 2 * c];
                        let (td, ta) = ((t >> 4) as usize, (t & 15) as usize);
                        if td > 3 || ta > 3 || dc[td].is_none() || ac[ta].is_none() {
                            return Err("falta una tabla de Huffman".into());
                        }
                        tablas.push((td, ta));
                    }
                    let fin_cabecera = i + largo;
                    let comps: Vec<(u8, usize, usize, [i32; 64])> = comps
                        .iter()
                        .map(|&(id, h, v, tq)| {
                            let mut tabla = cuant[tq].unwrap_or([1; 64]);
                            // Un 0 no tiene sentido y rompería las predicciones.
                            for t in tabla.iter_mut() {
                                *t = (*t).max(1);
                            }
                            (id, h, v, tabla)
                        })
                        .collect();
                    return Ok(Jpeg::preparar(
                        ancho,
                        alto,
                        &comps,
                        &tablas,
                        reinicio,
                        fin_cabecera,
                        dc,
                        ac,
                    ));
                }
                _ => {}
            }
            i += largo;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn preparar(
        ancho: usize,
        alto: usize,
        comps: &[(u8, usize, usize, [i32; 64])],
        tablas: &[(usize, usize)],
        reinicio: usize,
        fin_cabecera: usize,
        dc: [Option<Huffman>; 4],
        ac: [Option<Huffman>; 4],
    ) -> Jpeg {
        let hmax = comps.iter().map(|c| c.1).max().unwrap_or(1);
        let vmax = comps.iter().map(|c| c.2).max().unwrap_or(1);
        let intercalado = comps.len() > 1;
        let mcux = ancho.div_ceil(8 * hmax);
        let mcuy = alto.div_ceil(8 * vmax);

        let mut componentes = Vec::new();
        for (c, &(_, h, v, cuant)) in comps.iter().enumerate() {
            let (bw, bh) = if intercalado {
                (mcux * h, mcuy * v)
            } else {
                // Un solo canal: sus bloques, sin rellenar hasta la MCU.
                (
                    (ancho * h).div_ceil(hmax).div_ceil(8),
                    (alto * v).div_ceil(vmax).div_ceil(8),
                )
            };
            componentes.push(Componente {
                cuant,
                h,
                v,
                td: tablas[c].0,
                ta: tablas[c].1,
                bw,
                bh,
                coef: vec![0; bw * bh * 64],
            });
        }

        let mut orden = Vec::new();
        let por_mcu;
        if intercalado {
            por_mcu = componentes.iter().map(|c| c.h * c.v).sum();
            for my in 0..mcuy {
                for mx in 0..mcux {
                    for (c, comp) in componentes.iter().enumerate() {
                        for v in 0..comp.v {
                            for h in 0..comp.h {
                                orden.push((c, (my * comp.v + v) * comp.bw + mx * comp.h + h));
                            }
                        }
                    }
                }
            }
        } else {
            por_mcu = 1;
            orden.extend((0..componentes[0].bw * componentes[0].bh).map(|b| (0, b)));
        }

        Jpeg {
            fin_cabecera,
            componentes,
            reinicio,
            orden,
            por_mcu,
            dc,
            ac,
        }
    }

    /// Lee la cabecera y descodifica los datos de la imagen. Devuelve el JPEG y dónde
    /// acaban los datos (lo que sigue es la cola: el marcador final y lo que haya).
    pub fn analizar(bytes: &[u8]) -> Result<(Jpeg, usize), String> {
        let mut jpeg = Jpeg::leer_cabecera(bytes)?;
        let fin = jpeg.descodificar(bytes)?;
        Ok((jpeg, fin))
    }

    fn descodificar(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let mut lector = Lector {
            datos: bytes,
            pos: self.fin_cabecera,
            acum: 0,
            n: 0,
        };
        let mut pred = vec![0i32; self.componentes.len()];
        let total = self.orden.len() / self.por_mcu;
        let mut rst = 0u8;
        for m in 0..total {
            if self.reinicio > 0 && m > 0 && m % self.reinicio == 0 {
                lector.alinear();
                lector.reinicio(rst)?;
                rst = (rst + 1) & 7;
                pred.fill(0);
            }
            for &(c, b) in &self.orden[m * self.por_mcu..(m + 1) * self.por_mcu] {
                let comp = &mut self.componentes[c];
                let dc = self.dc[comp.td].as_ref().ok_or("falta tabla DC")?;
                let ac = self.ac[comp.ta].as_ref().ok_or("falta tabla AC")?;
                let bloque = &mut comp.coef[b * 64..b * 64 + 64];
                leer_bloque(&mut lector, bloque, &mut pred[c], dc, ac)?;
            }
        }
        lector.alinear();
        Ok(lector.pos)
    }

    /// Vuelve a codificar los datos de la imagen (sin cabecera ni cola).
    pub fn codificar(&self) -> Result<Vec<u8>, String> {
        let mut escritor = Escritor {
            salida: Vec::new(),
            acum: 0,
            n: 0,
        };
        let mut pred = vec![0i32; self.componentes.len()];
        let total = self.orden.len() / self.por_mcu;
        let mut rst = 0u8;
        for m in 0..total {
            if self.reinicio > 0 && m > 0 && m % self.reinicio == 0 {
                escritor.alinear();
                escritor.salida.extend([0xFF, 0xD0 + rst]);
                rst = (rst + 1) & 7;
                pred.fill(0);
            }
            for &(c, b) in &self.orden[m * self.por_mcu..(m + 1) * self.por_mcu] {
                let comp = &self.componentes[c];
                let dc = self.dc[comp.td].as_ref().ok_or("falta tabla DC")?;
                let ac = self.ac[comp.ta].as_ref().ok_or("falta tabla AC")?;
                escribir_bloque(
                    &mut escritor,
                    &comp.coef[b * 64..b * 64 + 64],
                    &mut pred[c],
                    dc,
                    ac,
                )?;
            }
        }
        escritor.alinear();
        Ok(escritor.salida)
    }
}

/// El valor con signo de `s` bits `v`, como lo guarda JPEG (la función EXTEND de la norma).
pub(crate) fn extender(v: u32, s: u32) -> i32 {
    if s == 0 {
        0
    } else if v < (1 << (s - 1)) {
        v as i32 - (1 << s) + 1
    } else {
        v as i32
    }
}

/// El inverso de `extender`: la categoría (cuántos bits) de `v` y esos bits.
pub(crate) fn categoria(v: i32) -> (u32, u32) {
    if v == 0 {
        return (0, 0);
    }
    let s = 32 - v.unsigned_abs().leading_zeros();
    let bits = if v < 0 {
        (v - 1) as u32 & ((1 << s) - 1)
    } else {
        v as u32
    };
    (s, bits)
}

fn leer_bloque(
    lector: &mut Lector,
    bloque: &mut [i16],
    pred: &mut i32,
    dc: &Huffman,
    ac: &Huffman,
) -> Result<(), String> {
    let s = dc.leer(lector)? as u32;
    if s > 11 {
        return Err("DC fuera de rango".into());
    }
    let diff = extender(lector.bits(s)?, s);
    *pred += diff;
    bloque[0] = *pred as i16;
    let mut k = 1;
    while k < 64 {
        let rs = ac.leer(lector)?;
        let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
        if s == 0 {
            if r == 15 {
                k += 16;
                if k > 63 {
                    return Err("ZRL fuera del bloque".into());
                }
                continue;
            }
            if r != 0 {
                return Err("símbolo AC no válido".into());
            }
            break;
        }
        k += r;
        if k > 63 || s > 10 {
            return Err("coeficiente fuera del bloque".into());
        }
        bloque[k] = extender(lector.bits(s)?, s) as i16;
        k += 1;
    }
    Ok(())
}

fn escribir_bloque(
    escritor: &mut Escritor,
    bloque: &[i16],
    pred: &mut i32,
    dc: &Huffman,
    ac: &Huffman,
) -> Result<(), String> {
    let diff = bloque[0] as i32 - *pred;
    *pred = bloque[0] as i32;
    let (s, bits) = categoria(diff);
    dc.escribir(escritor, s as u8)?;
    escritor.bits(bits, s);
    let mut corrida = 0u32;
    for &v in &bloque[1..64] {
        if v == 0 {
            corrida += 1;
            continue;
        }
        while corrida > 15 {
            ac.escribir(escritor, 0xF0)?;
            corrida -= 16;
        }
        let (s, bits) = categoria(v as i32);
        ac.escribir(escritor, ((corrida << 4) | s) as u8)?;
        escritor.bits(bits, s);
        corrida = 0;
    }
    if corrida > 0 {
        ac.escribir(escritor, 0x00)?;
    }
    Ok(())
}

/// Lee bits de los datos de un JPEG, quitando los bytes de relleno tras 0xFF.
pub(crate) struct Lector<'a> {
    pub(crate) datos: &'a [u8],
    pub(crate) pos: usize,
    pub(crate) acum: u32,
    pub(crate) n: u32,
}

impl Lector<'_> {
    pub(crate) fn bit(&mut self) -> Result<u32, String> {
        if self.n == 0 {
            let b = *self.datos.get(self.pos).ok_or("datos cortados")?;
            if b == 0xFF {
                if self.datos.get(self.pos + 1) != Some(&0) {
                    return Err("marcador dentro de los datos".into());
                }
                self.pos += 2;
            } else {
                self.pos += 1;
            }
            self.acum = b as u32;
            self.n = 8;
        }
        self.n -= 1;
        Ok((self.acum >> self.n) & 1)
    }

    pub(crate) fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }

    /// Descarta los bits de relleno hasta el siguiente byte.
    pub(crate) fn alinear(&mut self) {
        self.n = 0;
    }

    pub(crate) fn reinicio(&mut self, n: u8) -> Result<(), String> {
        if self.datos.get(self.pos) == Some(&0xFF)
            && self.datos.get(self.pos + 1) == Some(&(0xD0 + n))
        {
            self.pos += 2;
            Ok(())
        } else {
            Err("falta un marcador de reinicio".into())
        }
    }
}

/// Escribe bits como los datos de un JPEG, poniendo el relleno tras cada 0xFF.
pub(crate) struct Escritor {
    pub(crate) salida: Vec<u8>,
    pub(crate) acum: u32,
    pub(crate) n: u32,
}

impl Escritor {
    pub(crate) fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.acum = (self.acum << 1) | ((v >> i) & 1);
            self.n += 1;
            if self.n == 8 {
                let b = self.acum as u8;
                self.salida.push(b);
                if b == 0xFF {
                    self.salida.push(0);
                }
                self.acum = 0;
                self.n = 0;
            }
        }
    }

    /// Rellena con unos hasta el siguiente byte, como hacen los codificadores.
    pub(crate) fn alinear(&mut self) {
        while self.n != 0 {
            self.bits(1, 1);
        }
    }
}
