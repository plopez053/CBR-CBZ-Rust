//! La maquinaria de predicción: contadores que aprenden, un mezclador que combina sus
//! predicciones y un codificador aritmético que gasta menos bits cuanto mejor se acierta.
//!
//! Todo con enteros: comprimir y descomprimir tienen que hacer exactamente las mismas
//! cuentas en cualquier ordenador, o el archivo no se podría recuperar. Con coma
//! flotante, un compilador o un procesador distinto podría redondear distinto.

/// Cuántos contextos se consultan en cada decisión. Los que una decisión no necesita
/// se rellenan con contextos fijos.
pub const N_CTX: usize = 15;
const N_ENTRADAS: usize = 2 * N_CTX + 1;

/// Tamaños de los grupos de pesos del mezclador (ver `Predictor::p`).
pub const SEL1: usize = 1024;
pub const SEL2: usize = 1024;
pub const SEL3: usize = 1024;
pub const SEL4: usize = 1024;
pub const APM1: usize = 1024;
pub const APM2: usize = 4096;

/// 2^bits líneas de 64 bytes en la tabla de contadores (64 MB).
const LINEAS_BITS: u32 = 20;

/// Cuánto aprenden los contadores: el lento acumula hasta 1023 observaciones, el
/// rápido olvida enseguida y sigue los cambios locales.
const LIMITE_LENTO: u32 = 1023;
const LIMITE_RAPIDO: u32 = 24;

/// Velocidad de aprendizaje del mezclador.
const APRENDIZAJE: i32 = 6;

/// De dominio logístico (-2047..2047, 8 bits de fracción) a probabilidad de 12 bits.
pub fn aplastar(d: i32) -> i32 {
    const T: [i32; 33] = [
        1, 2, 3, 6, 10, 16, 27, 45, 73, 120, 194, 310, 488, 747, 1101, 1546, 2047, 2549, 2994,
        3348, 3607, 3785, 3901, 3975, 4022, 4050, 4068, 4079, 4085, 4089, 4092, 4093, 4094,
    ];
    if d > 2047 {
        return 4095;
    }
    if d < -2047 {
        return 1;
    }
    let w = d & 127;
    let i = ((d >> 7) + 16) as usize;
    (T[i] * (128 - w) + T[i + 1] * w + 64) >> 7
}

/// La inversa de `aplastar`, en tabla.
fn tabla_estirar() -> Box<[i16; 4096]> {
    let mut t = Box::new([0i16; 4096]);
    let mut pi = 0usize;
    for x in -2047..=2047 {
        let v = aplastar(x) as usize;
        for p in pi..=v {
            t[p] = x as i16;
        }
        pi = v + 1;
    }
    for p in t.iter_mut().skip(pi) {
        *p = 2047;
    }
    t
}

/// Mezcla dos números en uno, para hacer los contextos.
#[inline]
pub fn mezclar(a: u64, b: u64) -> u64 {
    (a ^ b.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .rotate_left(29)
        .wrapping_mul(0xD6E8_FEB8_6659_FD93)
}

/// Un contexto hecho de varios datos.
#[inline]
pub fn ctx(campos: &[u64]) -> u64 {
    campos
        .iter()
        .fold(0x2545_F491_4F6C_DD1D, |h, &c| mezclar(h, c))
}

struct Mezclador {
    pesos: Vec<i32>,
    x: [i32; N_ENTRADAS],
    desde: [usize; 4],
    punto: [i32; 4],
    pr: [i32; 4],
    /// Segunda capa: cuánto fiarse de cada grupo, según el nodo.
    final_pesos: Vec<i32>,
    final_desde: usize,
    final_pr: i32,
}

impl Mezclador {
    fn nuevo() -> Mezclador {
        let mut pesos = vec![0i32; (SEL1 + SEL2 + SEL3 + SEL4) * N_ENTRADAS];
        for (i, p) in pesos.iter_mut().enumerate() {
            if i % N_ENTRADAS < 2 * N_CTX {
                *p = (1 << 16) / (2 * N_CTX as i32) * 2;
            }
        }
        Mezclador {
            pesos,
            x: [0; N_ENTRADAS],
            desde: [0; 4],
            punto: [0; 4],
            pr: [2048; 4],
            final_pesos: (0..SEL1 * 5)
                .map(|i| if i % 5 < 4 { 65536 / 4 } else { 0 })
                .collect(),
            final_desde: 0,
            final_pr: 2048,
        }
    }

    fn predecir(&mut self, x: &[i32; N_ENTRADAS], sel: [usize; 4]) -> (i32, i32) {
        self.x = *x;
        self.desde = [
            sel[0] * N_ENTRADAS,
            (SEL1 + sel[1]) * N_ENTRADAS,
            (SEL1 + SEL2 + sel[2]) * N_ENTRADAS,
            (SEL1 + SEL2 + SEL3 + sel[3]) * N_ENTRADAS,
        ];
        for m in 0..4 {
            let w = &self.pesos[self.desde[m]..self.desde[m] + N_ENTRADAS];
            let s = crate::vector::producto(x, w);
            let d = (s >> 16).clamp(-2047, 2047) as i32;
            self.punto[m] = d;
            self.pr[m] = aplastar(d);
        }
        self.final_desde = sel[0] * 5;
        let w = &self.final_pesos[self.final_desde..self.final_desde + 5];
        let s: i64 = self
            .punto
            .iter()
            .zip(w)
            .map(|(&a, &b)| a as i64 * b as i64)
            .sum::<i64>()
            + 256 * w[4] as i64;
        let d = (s >> 16).clamp(-2047, 2047) as i32;
        self.final_pr = aplastar(d);
        (self.final_pr, d)
    }

    fn actualizar(&mut self, y: i32) {
        let err = ((y << 12) - self.final_pr) as i64 * 2;
        for i in 0..5 {
            let x = if i < 4 { self.punto[i] } else { 256 } as i64;
            let w = &mut self.final_pesos[self.final_desde + i];
            *w = (*w as i64 + ((x * err) >> 14)).clamp(-(1 << 22), 1 << 22) as i32;
        }
        for m in 0..4 {
            let err = ((y << 12) - self.pr[m]) * APRENDIZAJE;
            let desde = self.desde[m];
            crate::vector::aprender(&mut self.pesos[desde..desde + N_ENTRADAS], &self.x, err);
        }
    }
}

/// Afina una probabilidad según un contexto pequeño (lo que en paq se llama APM o SSE).
struct Refinador {
    t: Vec<u16>,
    i: usize,
}

impl Refinador {
    fn nuevo(n: usize) -> Refinador {
        let mut t = vec![0u16; n * 33];
        for c in 0..n {
            for j in 0..33 {
                t[c * 33 + j] = (aplastar((j as i32 - 16) * 128) * 16) as u16;
            }
        }
        Refinador { t, i: 0 }
    }

    fn p(&mut self, estirada: i32, ctx: usize) -> i32 {
        let s = (estirada + 2048).clamp(0, 4095);
        let (lo, w) = ((s >> 7) as usize, s & 127);
        self.i = ctx * 33 + lo;
        ((self.t[self.i] as i32 * (128 - w) + self.t[self.i + 1] as i32 * w) >> 11).clamp(1, 4095)
    }

    fn actualizar(&mut self, y: i32) {
        let g = (y << 16) + (y << 7) - y - y;
        for i in [self.i, self.i + 1] {
            let t = self.t[i] as i32;
            self.t[i] = (t + ((g - t) >> 7)) as u16;
        }
    }
}

/// Una línea de caché de la tabla: los contadores de hasta 8 decisiones de un mismo
/// valor con un mismo contexto. Cada ranura lleva el contador lento y el rápido (ver
/// `contar` y `contar_rapido`); el rápido de la ranura 0 guarda además la firma del
/// contexto dueño de la línea.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Linea([[u32; 2]; 8]);

const LINEA_VACIA: Linea = Linea([[1 << 31, 1 << 31]; 8]);

/// Las líneas de un valor que se guardan a mano: un valor usa pocas (casi siempre la
/// primera), así que se buscan una vez y no en cada decisión.
const RECORDADAS: usize = 4;

/// Predice la probabilidad de cada bit y aprende de lo que sale.
///
/// Los contextos se dan una vez por valor (`valor_nuevo`): cada uno apunta a una línea
/// de la tabla con las ranuras de las decisiones de ese valor (`Ranura`). Así cada
/// contexto toca una línea de caché por valor y no una por decisión.
pub struct Predictor {
    tabla: Vec<Linea>,
    bases: [u64; N_CTX],
    /// Qué líneas del valor actual ya se han buscado (`u32::MAX`: ninguna) y dónde están.
    recordadas_k: [u32; RECORDADAS],
    recordadas: [[u32; N_CTX]; RECORDADAS],
    siguiente: usize,
    /// Las ranuras de la decisión en curso: línea de cada contexto y ranura en ella.
    lineas: [u32; N_CTX],
    ranura: usize,
    estirar: Box<[i16; 4096]>,
    reciproco: [i64; 1024],
    mezclador: Mezclador,
    apm1: Refinador,
    apm2: Refinador,
}

/// Dónde están los contadores de una decisión: la línea `k` del valor (0 es la primera
/// y la más usada) y la ranura dentro de ella.
#[derive(Clone, Copy)]
pub struct Ranura {
    pub k: u32,
    pub s: usize,
}

impl Default for Predictor {
    fn default() -> Self {
        let mut reciproco = [0i64; 1024];
        for (n, r) in reciproco.iter_mut().enumerate() {
            *r = (2 << 16) / (2 * n as i64 + 3);
        }
        Predictor {
            tabla: vec![LINEA_VACIA; 1 << LINEAS_BITS],
            bases: [0; N_CTX],
            recordadas_k: [u32::MAX; RECORDADAS],
            recordadas: [[0; N_CTX]; RECORDADAS],
            siguiente: 0,
            lineas: [0; N_CTX],
            ranura: 0,
            estirar: tabla_estirar(),
            reciproco,
            mezclador: Mezclador::nuevo(),
            apm1: Refinador::nuevo(APM1),
            apm2: Refinador::nuevo(APM2),
        }
    }
}

impl Predictor {
    /// Empieza un valor nuevo con estos contextos, y pide a la memoria sus primeras
    /// líneas para que estén cuando hagan falta.
    pub fn valor_nuevo(&mut self, bases: &[u64; N_CTX]) {
        self.bases = *bases;
        self.recordadas_k = [u32::MAX; RECORDADAS];
        self.siguiente = 0;
        #[cfg(target_arch = "x86_64")]
        for &h in bases {
            let cubo = (h >> (64 - LINEAS_BITS)) as usize & !1;
            // SAFETY: solo es una pista para la caché; las dos líneas están en la tabla.
            unsafe {
                use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
                let p = self.tabla.as_ptr().add(cubo) as *const i8;
                _mm_prefetch(p, _MM_HINT_T0);
                _mm_prefetch(p.add(64), _MM_HINT_T0);
            }
        }
    }

    /// La línea del contexto `h`. Dos líneas vecinas forman un cubo; la ranura 0 de cada
    /// una lleva 10 bits de firma del contexto para notar las colisiones. Si ninguna de
    /// las dos es suya, se queda con la menos usada y la vacía. Sin saltos que dependan
    /// de los datos.
    #[inline]
    fn linea(&mut self, h: u64) -> u32 {
        let cubo = (h >> (64 - LINEAS_BITS)) as usize & !1;
        let firma = ((h >> (64 - LINEAS_BITS - 10)) & 1023) as u32;
        let (a, b) = (self.tabla[cubo].0[0], self.tabla[cubo + 1].0[0]);
        let es_a = ((a[1] >> 5) & 1023 == firma) as usize;
        let es_b = ((b[1] >> 5) & 1023 == firma) as usize;
        if es_a | es_b != 0 {
            return (cubo + (1 - es_a)) as u32;
        }
        let j = cubo + ((b[0] & 1023) < (a[0] & 1023)) as usize;
        let mut nueva = LINEA_VACIA;
        nueva.0[0][1] |= firma << 5;
        self.tabla[j] = nueva;
        j as u32
    }

    /// Las líneas `k` de los contextos del valor actual, buscándolas si no se tienen.
    fn lineas_de(&mut self, k: u32) -> usize {
        if let Some(c) = self.recordadas_k.iter().position(|&r| r == k) {
            return c;
        }
        let c = self.siguiente;
        self.siguiente = (c + 1) % RECORDADAS;
        self.recordadas_k[c] = k;
        for i in 0..N_CTX {
            let h = if k == 0 {
                self.bases[i]
            } else {
                mezclar(self.bases[i], k as u64)
            };
            self.recordadas[c][i] = self.linea(h);
        }
        c
    }

    /// Probabilidad (de 12 bits) de que el siguiente bit sea 1, para la decisión de la
    /// ranura `r` del valor actual. `sel` elige los grupos de pesos del mezclador y `apm`
    /// los de los refinadores.
    pub fn p(&mut self, r: Ranura, sel: [usize; 4], apm: [usize; 2]) -> u32 {
        let c = self.lineas_de(r.k);
        self.lineas = self.recordadas[c];
        self.ranura = r.s;
        let mut x = [0i32; N_ENTRADAS];
        for i in 0..N_CTX {
            let [lento, rapido] = self.tabla[self.lineas[i] as usize].0[r.s];
            x[2 * i] = self.estirar[(lento >> 20) as usize] as i32;
            x[2 * i + 1] = self.estirar[(rapido >> 20) as usize] as i32;
        }
        x[2 * N_CTX] = 256;
        let (pr, estirada) = self.mezclador.predecir(&x, sel);
        let p1 = self.apm1.p(estirada, apm[0]);
        let p2 = self.apm2.p(estirada, apm[1]);
        ((pr + p1 + 2 * p2 + 2) >> 2).clamp(1, 4095) as u32
    }

    /// Aprende de `bit`, el valor real que acaba de salir.
    pub fn actualizar(&mut self, bit: bool) {
        let y = bit as i32;
        for i in 0..N_CTX {
            let par = &mut self.tabla[self.lineas[i] as usize].0[self.ranura];
            par[0] = contar(par[0], y, LIMITE_LENTO, &self.reciproco);
            par[1] = contar_rapido(par[1], y, &self.reciproco);
        }
        self.mezclador.actualizar(y);
        self.apm1.actualizar(y);
        self.apm2.actualizar(y);
    }
}

#[inline]
fn contar(v: u32, y: i32, limite: u32, reciproco: &[i64; 1024]) -> u32 {
    let n = v & 1023;
    let p = (v >> 10) as i64;
    let objetivo = if y == 1 { (1 << 22) - 1 } else { 0 };
    let p = (p + (((objetivo - p) * reciproco[n as usize]) >> 16)).clamp(0, (1 << 22) - 1);
    let n = if n < limite { n + 1 } else { limite };
    ((p as u32) << 10) | n
}

/// Como `contar`, para el contador rápido: solo usa 5 bits de cuenta y guarda la firma
/// del contexto en los otros 5.
#[inline]
fn contar_rapido(v: u32, y: i32, reciproco: &[i64; 1024]) -> u32 {
    let n = v & 31;
    let p = (v >> 15) as i64;
    let objetivo = if y == 1 { (1 << 17) - 1 } else { 0 };
    let p = (p + (((objetivo - p) * reciproco[n as usize]) >> 16)).clamp(0, (1 << 17) - 1);
    let n = if n < LIMITE_RAPIDO {
        n + 1
    } else {
        LIMITE_RAPIDO
    };
    ((p as u32) << 15) | (v & (1023 << 5)) | n
}

/// Codificador aritmético binario (el de lpaq, con 32 bits de precisión).
pub struct Codificador {
    x1: u32,
    x2: u32,
    pub salida: Vec<u8>,
}

impl Default for Codificador {
    fn default() -> Self {
        Codificador {
            x1: 0,
            x2: u32::MAX,
            salida: Vec::new(),
        }
    }
}

impl Codificador {
    /// Codifica `bit` sabiendo que la probabilidad de que sea 1 es `p` (de 12 bits).
    pub fn codificar(&mut self, bit: bool, p: u32) {
        let xmid = self.x1 + ((((self.x2 - self.x1) as u64) * p as u64) >> 12) as u32;
        if bit {
            self.x2 = xmid;
        } else {
            self.x1 = xmid + 1;
        }
        while (self.x1 ^ self.x2) & 0xFF00_0000 == 0 {
            self.salida.push((self.x2 >> 24) as u8);
            self.x1 <<= 8;
            self.x2 = (self.x2 << 8) | 255;
        }
    }

    /// Cierra el flujo y devuelve lo codificado.
    pub fn terminar(mut self) -> Vec<u8> {
        self.salida.extend(self.x1.to_be_bytes());
        self.salida
    }
}

/// El codificador aritmético al revés: saca los bits de lo que dejó `Codificador`.
pub struct Descodificador<'a> {
    datos: &'a [u8],
    pos: usize,
    x1: u32,
    x2: u32,
    x: u32,
}

impl<'a> Descodificador<'a> {
    pub fn nuevo(datos: &'a [u8]) -> Descodificador<'a> {
        let mut d = Descodificador {
            datos,
            pos: 0,
            x1: 0,
            x2: u32::MAX,
            x: 0,
        };
        for _ in 0..4 {
            d.x = (d.x << 8) | d.byte();
        }
        d
    }

    fn byte(&mut self) -> u32 {
        let b = self.datos.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        b as u32
    }

    pub fn descodificar(&mut self, p: u32) -> bool {
        let xmid = self.x1 + ((((self.x2 - self.x1) as u64) * p as u64) >> 12) as u32;
        let bit = self.x <= xmid;
        if bit {
            self.x2 = xmid;
        } else {
            self.x1 = xmid + 1;
        }
        while (self.x1 ^ self.x2) & 0xFF00_0000 == 0 {
            self.x1 <<= 8;
            self.x2 = (self.x2 << 8) | 255;
            self.x = (self.x << 8) | self.byte();
        }
        bit
    }

    /// Si se ha leído más allá del final, el archivo estaba cortado.
    pub fn cortado(&self) -> bool {
        self.pos > self.datos.len() + 4
    }
}
