//! Archivo de cómics: comprime las páginas JPEG sin perder nada, bastante más que JPEG
//! XL, a cambio de tardar más. Pensado para guardar lo ya leído.
//!
//! Cómo funciona, en corto:
//! - Cada JPEG, secuencial o progresivo, se descodifica hasta sus coeficientes (los
//!   números de cada bloque de 8x8 píxeles) y se comprueba que volviéndolos a codificar
//!   sale el mismo archivo. Si no, la página se guarda entera como bytes.
//! - Cada contexto apunta a una línea de caché de la tabla con los contadores de todas
//!   las decisiones de un mismo valor: se busca una vez por coeficiente, no por bit.
//! - Los coeficientes se comprimen bit a bit: para cada bit, muchos contextos (el mismo
//!   coeficiente en los bloques de alrededor, los anteriores del bloque, cuántos quedan
//!   por salir, lo que pide la continuidad de los píxeles con los cuatro vecinos...) dan
//!   su predicción; un mezclador las combina y un codificador aritmético gasta menos
//!   cuanto mejor se acierta. Al descomprimir se hacen exactamente las mismas
//!   predicciones, así que salen los mismos bits.
//! - El orden no es bloque a bloque sino por bandas de frecuencia (ver
//!   `Maquina::coeficientes`): así, al predecir un coeficiente, ya se conocen las
//!   frecuencias más bajas de los bloques de la derecha y de abajo, no solo los de
//!   arriba y la izquierda.
//! - El modelo sigue aprendiendo de una página a la siguiente: todas las de un tomo
//!   comparten escáner, tablas y estilo, y eso se aprovecha (paq8px no lo hace).
//!
//! El formato es nuestro y está congelado: un archivo hecho con él tiene que poder
//! abrirse siempre, así que el modelo ya no se puede cambiar sin romper lo guardado.
//!
//! Para afinar el modelo, `--features medir` imprime en qué se van los bits.

// Las cuentas de la DCT se leen mejor con índices (fila, columna) que con iteradores.
#![allow(clippy::needless_range_loop)]

mod jpeg;
mod modelo;
mod progresivo;
mod vector;

use jpeg::{Componente, Jpeg, ZIGZAG};
use modelo::{
    ctx, Codificador, Descodificador, Predictor, Ranura, APM1, APM2, N_CTX, SEL1, SEL2, SEL3, SEL4,
};
use progresivo::Progresivo;

/// Firma del formato: los 4 primeros bytes de cada página. El número es la versión; las
/// anteriores ya no existen ni se leen.
const MAGIA: &[u8; 4] = b"CAR3";

/// Exponente máximo de un valor (los coeficientes de 8 bits caben en 12).
const MAX_EXP: u32 = 15;

/// Lo más grande que se acepta al descomprimir para un trozo (cabecera, cola, página en
/// bruto): más es un archivo dañado.
const MAX_TROZO: usize = 1 << 28;

/// Cómo quedó cada página al comprimir.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Informe {
    /// Páginas JPEG comprimidas por sus coeficientes.
    pub jpeg: usize,
    /// Páginas guardadas como bytes (no eran JPEG secuenciales que se puedan rehacer).
    pub en_bruto: usize,
}

/// Comprime las páginas de un tomo en un solo bloque. Van en orden: el modelo aprende
/// de las anteriores para las siguientes.
pub fn comprimir(paginas: &[&[u8]]) -> (Vec<u8>, Informe) {
    let mut maquina = Maquina::nueva(Canal::Codificar(Codificador::default()));
    let mut informe = Informe::default();
    for pagina in paginas {
        if maquina.comprimir_pagina(pagina) {
            informe.jpeg += 1;
        } else {
            informe.en_bruto += 1;
        }
    }
    #[cfg(feature = "medir")]
    {
        let nombres = [
            "cabecera", "-", "n-ceros", "ac-cero", "ac-exp", "ac-signo", "ac-mant", "dc",
        ];
        let total: f64 = maquina.medidas.iter().flatten().sum();
        eprintln!("[medir] total {:.0} bytes", total / 8.0);
        for (c, fila) in maquina.medidas.iter().enumerate() {
            if fila.iter().sum::<f64>() == 0.0 {
                continue;
            }
            let linea: Vec<String> = nombres
                .iter()
                .zip(fila)
                .zip(&maquina.cuentas[c])
                .map(|((n, b), k)| {
                    format!(
                        "{n} {:.1}% ({:.3} b/dec)",
                        b * 100.0 / total,
                        b / (*k as f64).max(1.0)
                    )
                })
                .collect();
            eprintln!("[medir] canal {c}: {}", linea.join("  "));
        }
    }
    let Canal::Codificar(codificador) = maquina.canal else {
        unreachable!()
    };
    let mut salida = MAGIA.to_vec();
    salida.extend((paginas.len() as u32).to_le_bytes());
    salida.extend(codificador.terminar());
    (salida, informe)
}

/// Comprime una sola página. Devuelve `None` si no es un JPEG (secuencial o progresivo)
/// que este formato sepa rehacer byte a byte (un PNG, un JPEG aritmético...): para esas
/// conviene otro formato.
pub fn comprimir_pagina(jpeg: &[u8]) -> Option<Vec<u8>> {
    let (archivo, informe) = comprimir(&[jpeg]);
    (informe.en_bruto == 0).then_some(archivo)
}

/// Devuelve la página de [`comprimir_pagina`] tal como era.
pub fn descomprimir_pagina(datos: &[u8]) -> Result<Vec<u8>, String> {
    let mut paginas = descomprimir(datos)?;
    if paginas.len() != 1 {
        return Err("no es una página suelta".into());
    }
    Ok(paginas.remove(0))
}

/// Dice si unos bytes son de este formato.
pub fn es_archivo(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIA)
}

/// Devuelve las páginas tal como eran, byte a byte.
pub fn descomprimir(datos: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    if datos.len() < 8 || &datos[..4] != MAGIA {
        return Err("no es un archivo de este formato".into());
    }
    let n = u32::from_le_bytes([datos[4], datos[5], datos[6], datos[7]]) as usize;
    let mut maquina = Maquina::nueva(Canal::Descodificar(Descodificador::nuevo(&datos[8..])));
    let mut paginas = Vec::with_capacity(n.min(10_000));
    for _ in 0..n {
        paginas.push(maquina.descomprimir_pagina()?);
        if let Canal::Descodificar(d) = &maquina.canal {
            if d.cortado() {
                return Err("archivo cortado".into());
            }
        }
    }
    Ok(paginas)
}

enum Canal<'a> {
    Codificar(Codificador),
    Descodificar(Descodificador<'a>),
}

/// Completa los contextos de una decisión hasta `N_CTX` con contextos fijos (cada uno
/// distinto), que hacen de modelo de orden cero.
fn rellenar(contextos: &[u64]) -> [u64; N_CTX] {
    std::array::from_fn(|i| {
        contextos
            .get(i)
            .copied()
            .unwrap_or_else(|| ctx(&[90, i as u64, contextos.first().copied().unwrap_or(0)]))
    })
}

/// Escala casi logarítmica para los contextos: 0, 1, 2, 3-4, 5-8... hasta 8.
fn q(v: i32) -> u64 {
    match v.unsigned_abs() {
        0 => 0,
        1 => 1,
        2 => 2,
        3..=4 => 3,
        5..=8 => 4,
        9..=16 => 5,
        17..=32 => 6,
        33..=64 => 7,
        _ => 8,
    }
}

fn signo(v: i32) -> u64 {
    match v.signum() {
        0 => 0,
        1 => 1,
        _ => 2,
    }
}

/// Los grupos del mezclador y de los refinadores que usa una familia de valores.
#[derive(Clone, Copy)]
struct Familia {
    sel1: usize,
    sel2: usize,
    paso2: usize,
    apm2: usize,
}

struct Maquina<'a> {
    pred: Predictor,
    canal: Canal<'a>,
    /// Los últimos bytes de cabeceras y colas, para el modelo de bytes.
    historia: u64,
    /// La cabecera de la página anterior: la de la siguiente suele ser casi igual.
    referencia: Vec<u8>,
    pos_referencia: usize,
    /// El grupo de pesos del tercer selector del mezclador para lo que se codifique ahora.
    sel3: usize,
    sel4: usize,
    /// Qué se está codificando (canal y tipo de dato), para medir con `--features medir`.
    categoria: usize,
    comp: usize,
    /// Bits y decisiones por canal y tipo de dato.
    #[cfg(feature = "medir")]
    medidas: [[f64; 8]; 4],
    #[cfg(feature = "medir")]
    cuentas: [[u64; 8]; 4],
}

impl<'a> Maquina<'a> {
    fn nueva(canal: Canal<'a>) -> Maquina<'a> {
        Maquina {
            pred: Predictor::default(),
            canal,
            historia: 0,
            referencia: Vec::new(),
            pos_referencia: usize::MAX,
            sel3: 0,
            sel4: 0,
            categoria: 0,
            comp: 0,
            #[cfg(feature = "medir")]
            medidas: [[0.0; 8]; 4],
            #[cfg(feature = "medir")]
            cuentas: [[0; 8]; 4],
        }
    }

    #[cfg(feature = "medir")]
    fn medir(&mut self, p: u32, y: bool) {
        let pr = if y { p } else { 4096 - p } as f64 / 4096.0;
        self.medidas[self.comp.min(3)][self.categoria.min(7)] -= pr.log2();
        self.cuentas[self.comp.min(3)][self.categoria.min(7)] += 1;
    }

    /// Codifica (o descodifica) un bit del valor actual (ver `Predictor::valor_nuevo`),
    /// con sus contadores en la ranura `r`.
    fn bit(&mut self, r: Ranura, sel: [usize; 2], apm: [usize; 2], b: bool) -> bool {
        let p = self.pred.p(
            r,
            [
                sel[0] % SEL1,
                sel[1] % SEL2,
                self.sel3 % SEL3,
                self.sel4 % SEL4,
            ],
            [apm[0] % APM1, apm[1] % APM2],
        );
        let y = match &mut self.canal {
            Canal::Codificar(c) => {
                c.codificar(b, p);
                b
            }
            Canal::Descodificar(d) => d.descodificar(p),
        };
        #[cfg(feature = "medir")]
        self.medir(p, y);
        self.pred.actualizar(y);
        y
    }

    /// Un bit suelto: un valor de una sola decisión.
    fn bit_suelto(
        &mut self,
        bases: &[u64; N_CTX],
        sel: [usize; 2],
        apm: [usize; 2],
        b: bool,
    ) -> bool {
        self.pred.valor_nuevo(bases);
        self.bit(Ranura { k: 0, s: 0 }, sel, apm, b)
    }

    fn decision(&mut self, f: Familia, nodo: usize, clase: usize, b: bool) -> bool {
        let s2 = f.sel2 + clase * f.paso2;
        let a2 = f.apm2 + nodo.min(63) * 32;
        if self.categoria >= 3 && self.categoria < 7 {
            self.categoria = 3 + clase;
        }
        self.bit(RANURAS[nodo], [f.sel1 + nodo, s2], [s2, a2], b)
    }

    /// Un entero con signo: ¿es cero?, su tamaño en bits (unario), el signo y el resto.
    /// Al descomprimir, `v` no se usa: el valor sale de los bits.
    fn valor(&mut self, bases: &[u64; N_CTX], f: Familia, v: i32) -> i32 {
        let a = v.unsigned_abs();
        self.pred.valor_nuevo(bases);
        if !self.decision(f, 0, 0, a != 0) {
            return 0;
        }
        let e_real = 32 - a.leading_zeros();
        let mut e = 1u32;
        while e < MAX_EXP && self.decision(f, e as usize, 1, e_real > e) {
            e += 1;
        }
        let negativo = self.decision(f, 16, 2, v < 0);
        let mut m = 1u32;
        for i in (0..e - 1).rev() {
            let nodo = 20 + (e * 16 + i) as usize;
            let b = self.decision(f, nodo, 3, (a >> i) & 1 == 1);
            m = (m << 1) | b as u32;
        }
        if negativo {
            -(m as i32)
        } else {
            m as i32
        }
    }

    fn numero(&mut self, proposito: u64, v: u32) -> u32 {
        let mut r = 0u32;
        for i in (0..32).rev() {
            let mut bases = [0u64; N_CTX];
            for (j, b) in bases.iter_mut().enumerate() {
                *b = ctx(&[60, proposito, i as u64, j as u64]);
            }
            let bit = self.bit_suelto(
                &bases,
                [720 + i, 700 + i],
                [700 + i, 5500 + i],
                (v >> i) & 1 == 1,
            );
            r |= (bit as u32) << i;
        }
        r
    }

    fn bandera(&mut self, proposito: u64, b: bool) -> bool {
        let mut bases = [0u64; N_CTX];
        for (j, c) in bases.iter_mut().enumerate() {
            *c = ctx(&[70, proposito, j as u64]);
        }
        self.bit_suelto(&bases, [760, 740], [740, 5600], b)
    }

    fn byte(&mut self, b: u8) -> u8 {
        let h = self.historia;
        let referencia = self.referencia.get(self.pos_referencia).copied();
        let r = referencia.map_or(256, |r| r as u64);
        let mut c0 = 1u64;
        for i in (0..8).rev() {
            let bases = rellenar(&[
                ctx(&[50, c0]),
                ctx(&[51, h & 0xFF, c0]),
                ctx(&[52, h & 0xFFFF, c0]),
                ctx(&[53, h & 0xFF_FFFF, c0]),
                ctx(&[54, h & 0xFFFF_FFFF, c0]),
                ctx(&[55, h & 0xFFFF_FFFF_FFFF, c0]),
                ctx(&[56, r, c0]),
                ctx(&[57, r, h & 0xFF, c0]),
                ctx(&[58, r, h & 0xFFFF, c0]),
                ctx(&[59, h, c0]),
            ]);
            let bit = self.bit_suelto(
                &bases,
                [700 + 7 - i, 400 + c0 as usize],
                [400 + c0 as usize, 5100 + c0 as usize],
                (b >> i) & 1 == 1,
            );
            c0 = c0 * 2 + bit as u64;
        }
        let v = (c0 - 256) as u8;
        self.historia = (h << 8) | v as u64;
        if self.pos_referencia != usize::MAX {
            self.pos_referencia += 1;
        }
        v
    }

    /// `n` bytes: al comprimir salen de `datos`; al descomprimir, `datos` va vacío.
    fn bytes(&mut self, n: usize, datos: &[u8]) -> Vec<u8> {
        (0..n)
            .map(|i| self.byte(datos.get(i).copied().unwrap_or(0)))
            .collect()
    }

    /// Una cabecera, comparándola byte a byte con la de la página anterior.
    fn cabecera(&mut self, n: usize, datos: &[u8]) -> Vec<u8> {
        self.pos_referencia = 0;
        let cabecera = self.bytes(n, datos);
        self.pos_referencia = usize::MAX;
        self.referencia = cabecera.clone();
        cabecera
    }

    /// Comprime una página. Devuelve si se ha podido tratar como JPEG.
    fn comprimir_pagina(&mut self, bytes: &[u8]) -> bool {
        self.categoria = 0;
        self.comp = 0;
        self.sel4 = 0;
        let preparado = Jpeg::analizar(bytes).ok().filter(|(jpeg, fin)| {
            jpeg.codificar()
                .is_ok_and(|datos| datos == bytes[jpeg.fin_cabecera..*fin])
        });
        match preparado {
            Some((mut jpeg, fin)) => {
                self.bandera(1, true);
                let cabecera = &bytes[..jpeg.fin_cabecera];
                self.numero(1, cabecera.len() as u32);
                self.cabecera(cabecera.len(), cabecera);
                self.coeficientes(&mut jpeg.componentes);
                self.categoria = 0;
                self.comp = 0;
                self.sel4 = 0;
                let cola = &bytes[fin..];
                self.numero(2, cola.len() as u32);
                self.bytes(cola.len(), cola);
                true
            }
            None => {
                self.bandera(1, false);
                // Un JPEG progresivo: el esqueleto (todo menos los datos de los
                // escaneos) como bytes y los coeficientes como los de uno secuencial.
                if let Ok(mut progresivo) = Progresivo::analizar(bytes) {
                    self.bandera(4, true);
                    let esqueleto = progresivo.esqueleto().to_vec();
                    self.numero(4, esqueleto.len() as u32);
                    self.cabecera(esqueleto.len(), &esqueleto);
                    self.coeficientes(&mut progresivo.componentes);
                    return true;
                }
                self.bandera(4, false);
                self.numero(3, bytes.len() as u32);
                self.bytes(bytes.len(), bytes);
                false
            }
        }
    }

    fn descomprimir_pagina(&mut self) -> Result<Vec<u8>, String> {
        self.sel4 = 0;
        if self.bandera(1, false) {
            let n = self.numero(1, 0) as usize;
            if n > MAX_TROZO {
                return Err("archivo dañado".into());
            }
            let cabecera = self.cabecera(n, &[]);
            let mut jpeg = Jpeg::leer_cabecera(&cabecera)?;
            self.coeficientes(&mut jpeg.componentes);
            self.sel4 = 0;
            let datos = jpeg.codificar()?;
            let n = self.numero(2, 0) as usize;
            if n > MAX_TROZO {
                return Err("archivo dañado".into());
            }
            let cola = self.bytes(n, &[]);
            let mut pagina = cabecera;
            pagina.extend(datos);
            pagina.extend(cola);
            Ok(pagina)
        } else if self.bandera(4, false) {
            let n = self.numero(4, 0) as usize;
            if n > MAX_TROZO {
                return Err("archivo dañado".into());
            }
            let esqueleto = self.cabecera(n, &[]);
            let mut progresivo = Progresivo::desde_esqueleto(&esqueleto)?;
            self.coeficientes(&mut progresivo.componentes);
            progresivo.codificar()
        } else {
            let n = self.numero(3, 0) as usize;
            if n > MAX_TROZO {
                return Err("archivo dañado".into());
            }
            Ok(self.bytes(n, &[]))
        }
    }

    /// Los coeficientes de todos los bloques, canal a canal.
    ///
    /// Orden: primero cuántos AC no son cero en cada bloque; luego el DC de cada bloque;
    /// y luego los AC por bandas (el coeficiente `k` de todos los bloques antes que el
    /// `k + 1`). Ir por bandas permite usar, al predecir un coeficiente, las frecuencias
    /// más bajas de los bloques de la derecha y de abajo, que bloque a bloque aún no se
    /// conocerían (medido: un 1,2 % menos que bloque a bloque; ir por bandas solo en las
    /// bajas no recupera nada). El DC antes que los AC pierde la predicción por
    /// continuidad de píxeles, pero gana más que eso en todas las bandas, que así conocen
    /// el DC propio y el de los cuatro vecinos (medido: 0,16 % mejor que el DC al final).
    fn coeficientes(&mut self, componentes: &mut [Componente]) {
        for (ci, comp) in componentes.iter_mut().enumerate() {
            let n = comp.bw * comp.bh;
            let mut plano = Plano {
                ci: ci as u64,
                cuant: comp.cuant,
                escala: escalas(&comp.cuant, ci > 0),
                bw: comp.bw,
                bh: comp.bh,
                conocido: vec![0i16; n * 64],
                est: vec![Estado::default(); n],
            };
            self.comp = ci;
            for i in 0..n {
                self.cuenta_no_ceros(&mut plano, &comp.coef, i);
            }
            for i in 0..n {
                self.dc(&mut plano, &comp.coef, i);
            }
            for k in 1..64 {
                for i in 0..n {
                    if plano.est[i].quedan > 0 {
                        self.coeficiente(&mut plano, &comp.coef, i, k);
                    }
                }
            }
            comp.coef.copy_from_slice(&plano.conocido);
        }
    }

    /// Cuántos AC del bloque `i` no son cero (al descomprimir, `coef` no se usa).
    fn cuenta_no_ceros(&mut self, plano: &mut Plano, coef: &[i16], i: usize) {
        let v = plano.vecinos(i);
        let ci = plano.ci;
        let real = coef[i * 64 + 1..i * 64 + 64]
            .iter()
            .filter(|&&x| x != 0)
            .count() as u32;
        let nz = |b: Option<usize>| b.map_or(99, |b| plano.est[b].nz as u64);
        let (na, nl, nai, nad) = (nz(v.arr), nz(v.izq), nz(v.ai), nz(v.ad));
        let (na2, nl2) = (nz(v.a2), nz(v.l2));
        let pred_nz = match (v.arr, v.izq) {
            (Some(_), Some(_)) => (na + nl).div_ceil(2),
            (Some(_), None) => na,
            (None, Some(_)) => nl,
            _ => 0,
        };
        let (suma, cuantos) = [v.arr, v.izq, v.ai, v.ad]
            .iter()
            .flatten()
            .fold((0u64, 0u64), |(s, c), &b| {
                (s + plano.est[b].nz as u64, c + 1)
            });
        let media4 = suma.checked_div(cuantos).unwrap_or(99);
        let bases = rellenar(&[
            ctx(&[20, ci, na, nl]),
            ctx(&[21, ci, pred_nz]),
            ctx(&[22, ci, media4]),
            ctx(&[23, ci, na, nai, nad]),
            ctx(&[24, ci, nl, nai]),
            ctx(&[25, ci, pred_nz / 2, q(na as i32 - nl as i32)]),
            ctx(&[26, ci, na, na2]),
            ctx(&[27, ci]),
            ctx(&[28, ci, nl, nl2]),
            ctx(&[29, ci, nad, na / 4]),
            ctx(&[19, ci, pred_nz / 4, nai / 4, nad / 4]),
        ]);
        self.categoria = 2;
        self.sel4 = 1016;
        let nz = self.arbol(
            &bases,
            6,
            300,
            256 + pred_nz.min(63) as usize,
            2048 + q(pred_nz as i32) as usize * 64,
            real,
        );
        plano.est[i].nz = nz;
        plano.est[i].quedan = nz;
    }

    /// El coeficiente `k` (en zigzag) del bloque `i`.
    fn coeficiente(&mut self, plano: &mut Plano, coef: &[i16], i: usize, k: usize) {
        let v = plano.vecinos(i);
        let ci = plano.ci;
        let cuant = plano.cuant;
        let e = plano.est[i];
        let propio = bloque_de(&plano.conocido, Some(i));
        let (ba, bl) = (
            bloque_de(&plano.conocido, v.arr),
            bloque_de(&plano.conocido, v.izq),
        );
        let (bai, bad) = (
            bloque_de(&plano.conocido, v.ai),
            bloque_de(&plano.conocido, v.ad),
        );
        let (ba2, bl2) = (
            bloque_de(&plano.conocido, v.a2),
            bloque_de(&plano.conocido, v.l2),
        );
        let (bd, bb) = (
            bloque_de(&plano.conocido, v.der),
            bloque_de(&plano.conocido, v.aba),
        );
        let esc = plano.escala;
        let ek = |x: i16| escalar(x as i32, esc[k]);
        let (va, vl) = (ek(ba[k]), ek(bl[k]));
        let (aa, al) = (va.abs(), vl.abs());
        let (vai, vad) = (ek(bai[k]), ek(bad[k]));
        let (va2, vl2) = (ek(ba2[k]), ek(bl2[k]));
        let pos = ZIGZAG[k];
        let (f, c) = (pos / 8, pos % 8);
        let (sf, sc) = (e.fila[f], e.columna[c]);
        let (quedan, p1, p2) = (e.quedan, e.p1, e.p2);
        let qr = q(quedan as i32);
        let ku = k as u64;
        // Lo que pide la continuidad de esta columna con el bloque de arriba (y con el
        // de abajo) y de esta fila con el de la izquierda (y el de la derecha), con lo
        // que ya se sabe de cada bloque (lo que falta, a cero).
        let pc = v
            .arr
            .map_or(0, |_| pred_parcial_columna(ba, propio, &cuant, f, c));
        let pf = v
            .izq
            .map_or(0, |_| pred_parcial_fila(bl, propio, &cuant, f, c));
        let pfd = v
            .der
            .map_or(0, |_| pred_parcial_fila_der(bd, propio, &cuant, f, c));
        let pcb = v
            .aba
            .map_or(0, |_| pred_parcial_columna_abajo(bb, propio, &cuant, f, c));
        let (pc, pf, pfd, pcb) = (
            escalar(pc, esc[k]),
            escalar(pf, esc[k]),
            escalar(pfd, esc[k]),
            escalar(pcb, esc[k]),
        );
        let en = |j: usize| escalar(propio[j] as i32, esc[j]);
        let arriba_dentro = if f > 0 { en(zz(f - 1, c)) } else { 0 };
        let izq_dentro = if c > 0 { en(zz(f, c - 1)) } else { 0 };
        let borde = (f == 0) as u64 * 2 + (c == 0) as u64;
        let ultimo = if k > 1 { en(k - 1) } else { 0 };
        let suma4 = pc + pf + pfd + pcb;
        self.sel4 = (e.nz.min(15) as usize) * 64
            + q(suma4).min(7) as usize * 8
            + signo(suma4) as usize * 2
            + (borde != 0) as usize;
        self.sel3 =
            (q(aa + al) as usize * 9 + q(pc.abs() + pf.abs() + pfd.abs() + pcb.abs()) as usize) * 8
                + qr.min(7) as usize;
        let bases = rellenar(&[
            ctx(&[1, ci, ku, quedan as u64]),
            ctx(&[
                156,
                ci,
                ku,
                signo(va),
                signo(vl),
                signo(pc + pcb),
                signo(pf + pfd),
            ]),
            ctx(&[4, ci, ku, q(p1), q(p2), qr]),
            ctx(&[5, ci, ku, q(sf), q(sc)]),
            ctx(&[6, ci, ku, pfd.clamp(-6, 6) as u64, pcb.clamp(-6, 6) as u64]),
            ctx(&[9, ci, ku, q(suma4), signo(suma4), qr]),
            ctx(&[
                11,
                ci,
                ku,
                va.clamp(-7, 7) as u64,
                vai.clamp(-7, 7) as u64,
                vad.clamp(-7, 7) as u64,
            ]),
            ctx(&[12, ci, ku, va2.clamp(-7, 7) as u64, vl2.clamp(-7, 7) as u64]),
            ctx(&[13, ci, ku, e.racha.min(20) as u64, qr]),
            ctx(&[17, ci, ku, q(arriba_dentro), q(izq_dentro), q(aa), q(al)]),
            ctx(&[18, ci, ku, signo(pc), q(pc), qr]),
            ctx(&[19, ci, ku, signo(pf), q(pf), qr]),
            ctx(&[150, ci, ku, pc.clamp(-6, 6) as u64, pf.clamp(-6, 6) as u64]),
            ctx(&[151, ci, ku, borde, q(pc + pf), signo(pc + pf), q(sf + sc)]),
            ctx(&[
                153,
                ci,
                ku,
                ultimo.clamp(-5, 5) as u64,
                arriba_dentro.clamp(-5, 5) as u64,
                qr,
            ]),
        ]);
        let familia = Familia {
            sel1: 0,
            sel2: k,
            paso2: 64,
            apm2: ((q(suma4) as usize).min(7) * 4 + signo(suma4) as usize) % 32,
        };
        self.categoria = 3;
        let valor = self.valor(&bases, familia, coef[i * 64 + k] as i32);
        plano.conocido[i * 64 + k] = valor as i16;
        let e = &mut plano.est[i];
        let a = escalar(valor.abs(), esc[k]);
        e.p2 = e.p1;
        e.p1 = a;
        e.racha = if valor == 0 { e.racha + 1 } else { 0 };
        if valor != 0 {
            e.quedan -= 1;
            e.fila[f] += a;
            e.columna[c] += a;
        }
    }

    /// El DC del bloque `i`, antes que sus AC. Los DC son la página a escala 1/8, y se
    /// predicen como en un codificador de imágenes sin pérdida (el GAP de CALIC): con los
    /// gradientes vertical y horizontal de los DC de alrededor se decide si el bloque
    /// sigue al de arriba, al de la izquierda o a una mezcla. Se codifica el resto.
    fn dc(&mut self, plano: &mut Plano, coef: &[i16], i: usize) {
        let v = plano.vecinos(i);
        let ci = plano.ci;
        let q0 = plano.cuant[0];
        let dc = |b: Option<usize>| b.map(|b| plano.conocido[b * 64] as i32);
        let (a, l, c, d) = (dc(v.arr), dc(v.izq), dc(v.ai), dc(v.ad));
        let (a2, l2, d2) = (dc(v.a2), dc(v.l2), dc(v.ad2));
        // En los bordes, lo que falta se rellena con lo que hay.
        let n = a.or(l).unwrap_or(0);
        let w = l.or(a).unwrap_or(0);
        let nw = c.unwrap_or((n + w) / 2);
        let ne = d.unwrap_or(n);
        let nn = a2.unwrap_or(n);
        let ww = l2.unwrap_or(w);
        let nne = d2.unwrap_or(ne);
        let dh = (w - ww).abs() + (n - nw).abs() + (n - ne).abs();
        let dv = (w - nw).abs() + (n - nn).abs() + (ne - nne).abs();
        // Los umbrales de CALIC son de píxel; un DC vale Q0/8 píxeles.
        let u = |t: i32| (t * 8 + q0 / 2) / q0;
        let gap = if dv - dh > u(80) {
            w
        } else if dh - dv > u(80) {
            n
        } else {
            let p = (w + n) / 2 + (ne - nw) / 4;
            if dv - dh > u(32) {
                (p + w) / 2
            } else if dv - dh > u(8) {
                (3 * p + w) / 4
            } else if dh - dv > u(32) {
                (p + n) / 2
            } else if dh - dv > u(8) {
                (3 * p + n) / 4
            } else {
                p
            }
        };
        let med = if nw >= n.max(w) {
            n.min(w)
        } else if nw <= n.min(w) {
            n.max(w)
        } else {
            n + w - nw
        };
        let pred = gap;
        // Lo claro que se espera el bloque, en 8 franjas: el papel blanco es lo más
        // frecuente y ahí el resto casi siempre es cero.
        let brillo = ((pred * q0 / 8 + 128).clamp(0, 255) >> 5) as u64;
        let res = |b: Option<usize>| b.map_or(0, |b| plano.est[b].res);
        let (ra, rl) = (res(v.arr), res(v.izq));
        let (gn, gw) = (n - w, n - nw);
        let bases = rellenar(&[
            ctx(&[40, ci, q(dh), q(dv)]),
            ctx(&[41, ci, q(gn), signo(gn)]),
            ctx(&[42, ci, q(rl), q(ra)]),
            ctx(&[43, ci, q(pred - med), signo(pred - med)]),
            ctx(&[44, ci, q(gw), q(w - nw), signo(gw), signo(w - nw)]),
            ctx(&[45, ci, signo(rl), signo(ra), q(rl.abs() + ra.abs())]),
            ctx(&[46, ci, q(dh + dv), q(rl)]),
            ctx(&[47, ci, q(ne - n), signo(ne - n), q(gn)]),
            ctx(&[48, ci, q(nn - n), q(ww - w), signo(nn - n), signo(ww - w)]),
            ctx(&[49, ci, q(dh), q(dv), signo(gn), q(ra)]),
            ctx(&[160, ci, brillo]),
            ctx(&[161, ci, brillo, q(dh + dv)]),
            ctx(&[162, ci, brillo, q(gn), signo(gn)]),
            ctx(&[163, ci, q(dh + dv), signo(rl), signo(ra)]),
        ]);
        let qd = q(dh + dv) as usize;
        self.sel4 = 1000 + qd;
        let familia = Familia {
            sel1: 400,
            sel2: 320 + qd,
            paso2: 16,
            apm2: 3000 + (brillo as usize * 9 + qd) % 32,
        };
        self.categoria = 7;
        let r = self.valor(&bases, familia, coef[i * 64] as i32 - pred);
        plano.conocido[i * 64] = (pred + r) as i16;
        plano.est[i].res = r;
    }

    /// Un número de `bits` bits, como árbol binario (cada bit con el prefijo ya visto).
    fn arbol(
        &mut self,
        bases: &[u64; N_CTX],
        bits: u32,
        nodo: usize,
        sel2: usize,
        apm2: usize,
        v: u32,
    ) -> u32 {
        self.pred.valor_nuevo(bases);
        let mut pref = 1u32;
        for b in (0..bits).rev() {
            // Cada 3 niveles del árbol caben en una línea (7 nodos): la del subárbol.
            let nivel = 31 - pref.leading_zeros();
            let raiz = pref >> (nivel % 3);
            let dentro = (1 << (nivel % 3)) | (pref & ((1 << (nivel % 3)) - 1));
            let r = Ranura {
                k: if nivel < 3 { 0 } else { raiz },
                s: dentro as usize,
            };
            let bit = self.bit(
                r,
                [nodo + pref as usize, sel2],
                [sel2, apm2 + pref as usize],
                (v >> b) & 1 == 1,
            );
            pref = pref * 2 + bit as u32;
        }
        pref - (1 << bits)
    }
}

/// Dónde van los contadores de cada nodo de `Maquina::valor`: los nodos más frecuentes
/// (¿es cero?, primeros bits del exponente, signo, primeros de la mantisa) comparten la
/// línea 0; los siguientes, las líneas 1 a 3, y los raros tienen cada uno la suya.
const RANURAS: [Ranura; 276] = {
    const fn mant(e: usize, i: usize) -> usize {
        20 + e * 16 + i
    }
    let orden: [usize; 32] = [
        0,
        1,
        16,
        2,
        mant(2, 0),
        3,
        mant(3, 1),
        mant(3, 0),
        4,
        mant(4, 2),
        mant(4, 1),
        mant(4, 0),
        5,
        mant(5, 3),
        mant(5, 2),
        mant(5, 1),
        mant(5, 0),
        6,
        mant(6, 4),
        mant(6, 3),
        mant(6, 2),
        mant(6, 1),
        mant(6, 0),
        7,
        mant(7, 5),
        mant(7, 4),
        mant(7, 3),
        mant(7, 2),
        mant(7, 1),
        mant(7, 0),
        8,
        9,
    ];
    let mut t = [Ranura { k: 0, s: 0 }; 276];
    let mut n = 0;
    while n < 276 {
        t[n] = Ranura {
            k: 100 + n as u32,
            s: 0,
        };
        n += 1;
    }
    let mut j = 0;
    while j < 32 {
        t[orden[j]] = Ranura {
            k: (j / 8) as u32,
            s: j % 8,
        };
        j += 1;
    }
    t
};

/// Lo que se sabe de un bloque mientras se codifica.
#[derive(Clone, Copy, Default)]
struct Estado {
    /// AC distintos de cero (en total y los que faltan por salir).
    nz: u32,
    quedan: u32,
    /// Suma de valores absolutos ya salidos por fila y por columna de la DCT.
    fila: [i32; 8],
    columna: [i32; 8],
    /// Valores absolutos de los dos últimos coeficientes codificados.
    p1: i32,
    p2: i32,
    /// Ceros seguidos desde el último coeficiente distinto de cero.
    racha: u32,
    /// El resto del DC respecto a su predicción.
    res: i32,
}

/// Un canal mientras se codifica.
struct Plano {
    ci: u64,
    cuant: [i32; 64],
    /// Por coeficiente (en zigzag), cuántos bits se quitan a los valores de los contextos
    /// (ver `escalas`).
    escala: [u32; 64],
    bw: usize,
    bh: usize,
    /// Los coeficientes ya codificados de cada bloque (el resto, a cero).
    conocido: Vec<i16>,
    est: Vec<Estado>,
}

/// Los bloques de alrededor de uno, si existen: arriba, izquierda, arriba-izquierda,
/// arriba-derecha, dos arriba, dos a la izquierda, derecha, abajo y dos arriba a la
/// derecha.
struct Vecinos {
    arr: Option<usize>,
    izq: Option<usize>,
    ai: Option<usize>,
    ad: Option<usize>,
    a2: Option<usize>,
    l2: Option<usize>,
    der: Option<usize>,
    aba: Option<usize>,
    /// Dos arriba y uno a la derecha (para el gradiente del DC).
    ad2: Option<usize>,
}

impl Plano {
    fn vecinos(&self, i: usize) -> Vecinos {
        let (bw, bh) = (self.bw, self.bh);
        let (by, bx) = (i / bw, i % bw);
        Vecinos {
            arr: (by > 0).then(|| i - bw),
            izq: (bx > 0).then(|| i - 1),
            ai: (by > 0 && bx > 0).then(|| i - bw - 1),
            ad: (by > 0 && bx + 1 < bw).then(|| i - bw + 1),
            a2: (by > 1).then(|| i - 2 * bw),
            l2: (bx > 1).then(|| i - 2),
            der: (bx + 1 < bw).then(|| i + 1),
            aba: (by + 1 < bh).then(|| i + bw),
            ad2: (by > 1 && bx + 1 < bw).then(|| i - 2 * bw + 1),
        }
    }
}

static CERO: [i16; 64] = [0; 64];

/// Las tablas de cuantización de ejemplo de la norma JPEG (luminancia y color), en
/// orden natural (fila * 8 + columna).
const TABLA_LUMA: [i32; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const TABLA_COLOR: [i32; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// Cuántos bits quitar a los valores de los contextos de cada coeficiente para que una
/// página de mucha calidad se parezca a una de calidad 75 (la tabla de la norma a la
/// mitad): el modelo se afinó con páginas de calidad 70 a 85, y con tablas más finas
/// los coeficientes son varias veces mayores y los contextos se saturan. Con calidad 85
/// o menos sale todo a 0 y nada cambia.
fn escalas(cuant: &[i32; 64], color: bool) -> [u32; 64] {
    let tabla = if color { &TABLA_COLOR } else { &TABLA_LUMA };
    std::array::from_fn(|k| {
        let referencia = tabla[ZIGZAG[k]] / 2;
        let mut s = 0;
        while s < 6 && (cuant[k] << (s + 1)) <= referencia {
            s += 1;
        }
        s
    })
}

/// `v` dividido entre 2^`s`, redondeando hacia cero (igual para positivos y negativos).
#[inline]
fn escalar(v: i32, s: u32) -> i32 {
    if v >= 0 {
        v >> s
    } else {
        -((-v) >> s)
    }
}

/// Los coeficientes conocidos del bloque `b` (todo a cero si no existe).
fn bloque_de(conocido: &[i16], b: Option<usize>) -> &[i16; 64] {
    match b {
        Some(b) => conocido[b * 64..b * 64 + 64].try_into().unwrap(),
        None => &CERO,
    }
}

/// Posición en zigzag de cada posición natural (fila * 8 + columna).
const ZZ: [usize; 64] = {
    let mut t = [0usize; 64];
    let mut k = 0;
    while k < 64 {
        t[ZIGZAG[k]] = k;
        k += 1;
    }
    t
};

fn zz(f: usize, c: usize) -> usize {
    ZZ[f * 8 + c]
}

/// cos(f·π/16) con 12 bits de fracción; para f = 0, el factor 1/√2 de la DCT.
const W: [i64; 8] = [2896, 4017, 3784, 3406, 2896, 2276, 1567, 799];

fn dividir(n: i64, d: i64) -> i32 {
    let r = if n >= 0 {
        (n + d / 2) / d
    } else {
        -((-n + d / 2) / d)
    };
    r.clamp(-2047, 2047) as i32
}

/// Para un coeficiente del interior (`f`, `c`): el valor que haría enlazar la columna
/// `c` con el bloque de arriba, contando con lo que ya se sabe de `b` (lo que falta, a
/// cero).
fn pred_parcial_columna(
    a: &[i16; 64],
    b: &[i16; 64],
    cuant: &[i32; 64],
    f: usize,
    c: usize,
) -> i32 {
    let mut num = 0i64;
    for g in 0..8 {
        let k = zz(g, c);
        let v = a[k] as i64 * cuant[k] as i64 * W[g];
        num += if g % 2 == 1 { -v } else { v };
        if g != f {
            num -= b[k] as i64 * cuant[k] as i64 * W[g];
        }
    }
    dividir(num, W[f] * cuant[zz(f, c)] as i64)
}

/// Lo mismo con la fila `f` y el bloque de la izquierda.
fn pred_parcial_fila(l: &[i16; 64], b: &[i16; 64], cuant: &[i32; 64], f: usize, c: usize) -> i32 {
    let mut num = 0i64;
    for g in 0..8 {
        let k = zz(f, g);
        let v = l[k] as i64 * cuant[k] as i64 * W[g];
        num += if g % 2 == 1 { -v } else { v };
        if g != c {
            num -= b[k] as i64 * cuant[k] as i64 * W[g];
        }
    }
    dividir(num, W[c] * cuant[zz(f, c)] as i64)
}

/// Como `pred_parcial_fila`, pero enlazando con el bloque de la derecha `r` (del que solo
/// se conocen sus frecuencias bajas).
fn pred_parcial_fila_der(
    r: &[i16; 64],
    b: &[i16; 64],
    cuant: &[i32; 64],
    f: usize,
    c: usize,
) -> i32 {
    let mut num = 0i64;
    for g in 0..8 {
        let k = zz(f, g);
        num += r[k] as i64 * cuant[k] as i64 * W[g];
        if g != c {
            let v = b[k] as i64 * cuant[k] as i64 * W[g];
            num -= if g % 2 == 1 { -v } else { v };
        }
    }
    let d = W[c] * cuant[zz(f, c)] as i64;
    let p = dividir(num, d);
    if c % 2 == 1 {
        -p
    } else {
        p
    }
}

/// Lo mismo con la columna `c` y el bloque de abajo `a`.
fn pred_parcial_columna_abajo(
    a: &[i16; 64],
    b: &[i16; 64],
    cuant: &[i32; 64],
    f: usize,
    c: usize,
) -> i32 {
    let mut num = 0i64;
    for g in 0..8 {
        let k = zz(g, c);
        num += a[k] as i64 * cuant[k] as i64 * W[g];
        if g != f {
            let v = b[k] as i64 * cuant[k] as i64 * W[g];
            num -= if g % 2 == 1 { -v } else { v };
        }
    }
    let d = W[f] * cuant[zz(f, c)] as i64;
    let p = dividir(num, d);
    if f % 2 == 1 {
        -p
    } else {
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_gris(ancho: u32, alto: u32, semilla: u32) -> Vec<u8> {
        let pixeles: Vec<u8> = (0..ancho * alto)
            .map(|i| {
                let (x, y) = (i % ancho, i / ancho);
                (((x * 7 + y * 3 + semilla) % 256) as u8) ^ (((x / 9 + y / 5) % 2) as u8 * 120)
            })
            .collect();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 75)
            .encode(&pixeles, ancho, alto, image::ExtendedColorType::L8)
            .unwrap();
        bytes
    }

    fn jpeg_color(ancho: u32, alto: u32) -> Vec<u8> {
        let rgb: Vec<u8> = (0..ancho * alto)
            .flat_map(|i| {
                let (x, y) = (i % ancho, i / ancho);
                [(x * 3) as u8, (y * 5) as u8, ((x ^ y) * 2) as u8]
            })
            .collect();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
            .encode(&rgb, ancho, alto, image::ExtendedColorType::Rgb8)
            .unwrap();
        bytes
    }

    #[test]
    fn un_jpeg_se_rehace_byte_a_byte() {
        for bytes in [jpeg_gris(77, 51, 1), jpeg_color(64, 40)] {
            let (jpeg, fin) = Jpeg::analizar(&bytes).unwrap();
            assert_eq!(jpeg.codificar().unwrap(), &bytes[jpeg.fin_cabecera..fin]);
        }
    }

    #[test]
    fn un_tomo_va_y_vuelve_exacto() {
        let paginas = [
            jpeg_gris(77, 51, 1),
            jpeg_gris(77, 51, 9),
            jpeg_color(64, 40),
            b"no soy un jpeg".to_vec(),
            Vec::new(),
        ];
        let referencias: Vec<&[u8]> = paginas.iter().map(|p| p.as_slice()).collect();
        let (archivo, informe) = comprimir(&referencias);
        assert_eq!(
            informe,
            Informe {
                jpeg: 3,
                en_bruto: 2
            }
        );
        assert_eq!(descomprimir(&archivo).unwrap(), paginas);
    }

    #[test]
    fn comprime_mas_que_el_jpeg() {
        let pagina = jpeg_gris(320, 240, 4);
        let (archivo, _) = comprimir(&[&pagina]);
        assert!(
            archivo.len() < pagina.len(),
            "{} >= {}",
            archivo.len(),
            pagina.len()
        );
    }

    #[test]
    fn un_jpeg_progresivo_va_y_vuelve() {
        let pagina = progresivo::tests::jpeg_de_prueba();
        let archivo = comprimir_pagina(&pagina).expect("el progresivo no se admite");
        assert!(es_archivo(&archivo));
        assert_eq!(descomprimir_pagina(&archivo).unwrap(), pagina);
    }

    #[test]
    fn una_pagina_suelta_va_y_vuelve() {
        let pagina = jpeg_gris(90, 70, 3);
        let archivo = comprimir_pagina(&pagina).unwrap();
        assert!(es_archivo(&archivo));
        assert_eq!(descomprimir_pagina(&archivo).unwrap(), pagina);
        assert_eq!(comprimir_pagina(b"no soy un jpeg"), None);
    }

    #[test]
    fn rechaza_lo_que_no_es_suyo_y_lo_cortado() {
        assert!(descomprimir(b"hola").is_err());
        let pagina = jpeg_gris(64, 64, 2);
        let (archivo, _) = comprimir(&[&pagina]);
        let cortado = &archivo[..archivo.len() / 2];
        assert_ne!(descomprimir(cortado).ok(), Some(vec![pagina]));
    }
}
