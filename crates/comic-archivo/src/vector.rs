//! Las dos cuentas más repetidas del mezclador, con instrucciones vectoriales (AVX2)
//! cuando el procesador las tiene: el producto de las entradas por los pesos y el ajuste
//! de los pesos tras cada bit.
//!
//! Son cuentas con enteros y dan exactamente lo mismo que la versión normal, que se usa
//! en procesadores sin AVX2: el formato no depende de cuál se use. Los tests lo
//! comprueban con valores en los extremos de lo posible.

/// Lo más grande que puede valer un peso, en positivo o negativo.
pub const PESO_MAX: i32 = 1 << 22;

/// Suma de `x[i] * w[i]`. Cada entrada cabe en 12 bits con signo y cada peso en 23, así
/// que el producto necesita 64 bits.
#[inline]
pub fn producto(x: &[i32], w: &[i32]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: el procesador tiene AVX2 (comprobado justo antes).
            return unsafe { producto_avx2(x, w) };
        }
    }
    producto_normal(x, w)
}

/// Suma a cada peso `(x[i] * err) >> 14` y lo deja entre `-PESO_MAX` y `PESO_MAX`.
/// `x` cabe en 12 bits con signo y `err` en 16, así que el producto cabe en 32 bits.
#[inline]
pub fn aprender(w: &mut [i32], x: &[i32], err: i32) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: el procesador tiene AVX2 (comprobado justo antes).
            return unsafe { aprender_avx2(w, x, err) };
        }
    }
    aprender_normal(w, x, err)
}

fn producto_normal(x: &[i32], w: &[i32]) -> i64 {
    x.iter().zip(w).map(|(&a, &b)| a as i64 * b as i64).sum()
}

fn aprender_normal(w: &mut [i32], x: &[i32], err: i32) {
    for (w, &x) in w.iter_mut().zip(x) {
        *w = (*w + ((x * err) >> 14)).clamp(-PESO_MAX, PESO_MAX);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn producto_avx2(x: &[i32], w: &[i32]) -> i64 {
    use std::arch::x86_64::*;
    let n = x.len().min(w.len());
    let mut i = 0;
    let mut suma = _mm256_setzero_si256();
    while i + 8 <= n {
        let a = _mm256_loadu_si256(x.as_ptr().add(i) as *const __m256i);
        let b = _mm256_loadu_si256(w.as_ptr().add(i) as *const __m256i);
        // `mul_epi32` multiplica los enteros de las posiciones pares (con signo, a 64
        // bits); desplazando 32 bits, las impares pasan a posiciones pares.
        let pares = _mm256_mul_epi32(a, b);
        let impares = _mm256_mul_epi32(_mm256_srli_epi64(a, 32), _mm256_srli_epi64(b, 32));
        suma = _mm256_add_epi64(suma, _mm256_add_epi64(pares, impares));
        i += 8;
    }
    let mut partes = [0i64; 4];
    _mm256_storeu_si256(partes.as_mut_ptr() as *mut __m256i, suma);
    partes.iter().sum::<i64>() + producto_normal(&x[i..n], &w[i..n])
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn aprender_avx2(w: &mut [i32], x: &[i32], err: i32) {
    use std::arch::x86_64::*;
    let n = x.len().min(w.len());
    let mut i = 0;
    let e = _mm256_set1_epi32(err);
    let (lo, hi) = (_mm256_set1_epi32(-PESO_MAX), _mm256_set1_epi32(PESO_MAX));
    while i + 8 <= n {
        let a = _mm256_loadu_si256(x.as_ptr().add(i) as *const __m256i);
        let p = w.as_mut_ptr().add(i) as *mut __m256i;
        let d = _mm256_srai_epi32(_mm256_mullo_epi32(a, e), 14);
        let nuevo = _mm256_min_epi32(
            _mm256_max_epi32(_mm256_add_epi32(_mm256_loadu_si256(p), d), lo),
            hi,
        );
        _mm256_storeu_si256(p, nuevo);
        i += 8;
    }
    aprender_normal(&mut w[i..n], &x[i..n], err);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Números de prueba repartidos por todo el rango, extremos incluidos.
    fn numeros(n: usize, semilla: u64, max: i32) -> Vec<i32> {
        let mut s = semilla;
        (0..n)
            .map(|i| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                match i % 7 {
                    0 => max,
                    1 => -max,
                    _ => ((s >> 33) as i64 % (2 * max as i64 + 1) - max as i64) as i32,
                }
            })
            .collect()
    }

    #[test]
    fn la_version_vectorial_da_lo_mismo() {
        for (n, semilla) in [(41, 1), (41, 2), (8, 3), (7, 4), (1, 5), (0, 6), (100, 7)] {
            let x = numeros(n, semilla, 2047);
            let w = numeros(n, semilla + 100, PESO_MAX);
            assert_eq!(producto(&x, &w), producto_normal(&x, &w));
            for err in [24_570, -24_570, 0, 1, -1, 12_345] {
                let (mut a, mut b) = (w.clone(), w.clone());
                aprender(&mut a, &x, err);
                aprender_normal(&mut b, &x, err);
                assert_eq!(a, b);
            }
        }
    }
}
