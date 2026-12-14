//! La cola de trabajo que comparten los hilos de miniaturas, portadas de internet y
//! selector de páginas.
//!
//! La interfaz la sustituye entera cuando cambia lo que se ve, así lo que queda fuera de
//! la pantalla al desplazarse rápido no hace esperar a lo que sí se ve.

use std::collections::{HashSet, VecDeque};
use std::hash::Hash;
use std::sync::{Condvar, Mutex};

struct Estado<P, K> {
    pendientes: VecDeque<P>,
    /// Las que algún hilo está haciendo ya: no se vuelven a poner en la cola.
    en_curso: HashSet<K>,
    cerrada: bool,
}

/// Peticiones pendientes de tipo `P`, cada una identificada por una clave `K`.
pub struct Cola<P, K> {
    estado: Mutex<Estado<P, K>>,
    aviso: Condvar,
    clave: fn(&P) -> K,
}

impl<P, K: Hash + Eq> Cola<P, K> {
    /// `clave` dice cuándo dos peticiones son la misma (para no hacerla dos veces a la vez).
    pub fn nueva(clave: fn(&P) -> K) -> Cola<P, K> {
        Cola {
            estado: Mutex::new(Estado {
                pendientes: VecDeque::new(),
                en_curso: HashSet::new(),
                cerrada: false,
            }),
            aviso: Condvar::new(),
            clave,
        }
    }

    /// Sustituye lo que quedaba por hacer por estas peticiones, en este orden. Se saltan
    /// las que algún hilo está haciendo ya.
    pub fn sustituir(&self, peticiones: impl IntoIterator<Item = P>) {
        let mut estado = self.estado.lock().unwrap();
        let en_curso = &estado.en_curso;
        estado.pendientes = peticiones
            .into_iter()
            .filter(|p| !en_curso.contains(&(self.clave)(p)))
            .collect();
        self.aviso.notify_all();
    }

    /// Espera a que haya una petición y la toma, marcándola en curso. `None` si la cola
    /// se ha cerrado y el hilo tiene que terminar.
    pub fn tomar(&self) -> Option<P> {
        let mut estado = self.estado.lock().unwrap();
        loop {
            if estado.cerrada {
                return None;
            }
            if let Some(peticion) = estado.pendientes.pop_front() {
                estado.en_curso.insert((self.clave)(&peticion));
                return Some(peticion);
            }
            estado = self.aviso.wait(estado).unwrap();
        }
    }

    /// Marca la petición como hecha. Hay que enviar el resultado antes: así la interfaz
    /// nunca la ve como pendiente y sin hacer a la vez, y no la vuelve a pedir.
    pub fn terminar(&self, peticion: &P) {
        let clave = (self.clave)(peticion);
        self.estado.lock().unwrap().en_curso.remove(&clave);
    }

    /// Despierta a los hilos para que vean que se ha cerrado y terminen.
    pub fn cerrar(&self) {
        self.estado.lock().unwrap().cerrada = true;
        self.aviso.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustituir_salta_lo_que_ya_se_hace() {
        let cola = Cola::nueva(|n: &u32| *n);
        cola.sustituir([1, 2, 3]);
        assert_eq!(cola.tomar(), Some(1));
        // El 1 está en curso: no se vuelve a poner; el 2 sí, porque la lista se sustituye.
        cola.sustituir([1, 2, 4]);
        assert_eq!(cola.tomar(), Some(2));
        assert_eq!(cola.tomar(), Some(4));
        cola.terminar(&1);
        cola.sustituir([1]);
        assert_eq!(cola.tomar(), Some(1));
    }

    #[test]
    fn cerrada_no_entrega_nada() {
        let cola = Cola::nueva(|n: &u32| *n);
        cola.sustituir([1]);
        cola.cerrar();
        assert_eq!(cola.tomar(), None);
    }
}
