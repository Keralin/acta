//! Una sola acta por carpeta de datos. Sin guardia, un segundo proceso (la
//! app instalada y una de desarrollo, o un relanzamiento tras actualizar)
//! crea SU icono en la barra de menús: dos iconos de acta a la vez.

use std::fs::{File, TryLockError};
use std::path::Path;

/// Candado exclusivo sobre `acta.lock`; el sistema lo libera al morir el proceso.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// Resultado de intentar tomar el candado.
#[derive(Debug)]
pub enum Acquire {
    /// Somos la única instancia.
    Owned(InstanceLock),
    /// Otra acta ya tiene el candado.
    AlreadyRunning,
    /// No se pudo abrir/bloquear el fichero (carpeta ilegible, sistema de
    /// ficheros sin soporte de bloqueo): no es "otra acta", hay que arrancar igualmente.
    Unavailable,
}

impl InstanceLock {
    pub fn acquire(root: &Path) -> Acquire {
        let Ok(file) = File::options().create(true).truncate(false).write(true).open(root.join("acta.lock")) else {
            return Acquire::Unavailable;
        };
        match file.try_lock() {
            Ok(()) => Acquire::Owned(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Acquire::AlreadyRunning,
            Err(TryLockError::Error(_)) => Acquire::Unavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_instance_cannot_take_the_lock_until_the_first_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let first = InstanceLock::acquire(dir.path());
        assert!(matches!(first, Acquire::Owned(_)));
        assert!(matches!(InstanceLock::acquire(dir.path()), Acquire::AlreadyRunning), "segunda instancia");
        drop(first);
        assert!(matches!(InstanceLock::acquire(dir.path()), Acquire::Owned(_)));
    }
}
