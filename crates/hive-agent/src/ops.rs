use crate::sandbox::Sandbox;
use hive_protocol::{Op, OpError, OpOutput, OpResult};
use std::fs::OpenOptions;
use std::io::Write;

pub struct Limits {
    pub max_write_bytes: usize,
}

pub fn execute(sb: &Sandbox, lim: &Limits, op: Op) -> OpResult {
    match op {
        Op::CreateFile {
            path,
            content,
            overwrite,
        } => create_file(sb, lim, &path, &content, overwrite),
    }
}

fn create_file(sb: &Sandbox, lim: &Limits, path: &str, content: &str, overwrite: bool) -> OpResult {
    if content.len() > lim.max_write_bytes {
        return Err(OpError::TooLarge(format!(
            "{} bytes; el máximo es {}",
            content.len(),
            lim.max_write_bytes
        )));
    }
    let target = sb.resolve_file_target(path)?;
    let shown = target.display().to_string();

    // Si existe y no es un archivo regular (carpeta, FIFO, enlace...), no se toca.
    if let Ok(m) = std::fs::symlink_metadata(&target) {
        if !overwrite {
            return Err(OpError::AlreadyExists(format!(
                "{shown} ya existe (pasá overwrite=true para reemplazarlo)"
            )));
        }
        if !m.file_type().is_file() {
            return Err(OpError::PathNotAllowed(format!(
                "{shown} existe y no es un archivo regular"
            )));
        }
    }

    let mut oo = OpenOptions::new();
    oo.write(true);
    if overwrite {
        oo.create(true).truncate(false);
    } else {
        oo.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        oo.custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = oo.open(&target).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => OpError::AlreadyExists(format!("{shown} ya existe")),
        _ if is_symlink_loop(&e) => {
            OpError::PathNotAllowed(format!("{shown} es un enlace simbólico"))
        }
        _ => OpError::Io(format!("{shown}: {e}")),
    })?;

    if overwrite {
        let m = f.metadata().map_err(|e| OpError::Io(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if m.nlink() > 1 {
                return Err(OpError::PathNotAllowed(format!(
                    "{shown} tiene enlaces duros; no lo piso"
                )));
            }
        }
        if !m.is_file() {
            return Err(OpError::PathNotAllowed(format!(
                "{shown} no es un archivo regular"
            )));
        }
        f.set_len(0).map_err(|e| OpError::Io(e.to_string()))?;
    }
    f.write_all(content.as_bytes())
        .map_err(|e| OpError::Io(format!("{shown}: {e}")))?;
    f.flush().map_err(|e| OpError::Io(e.to_string()))?;
    Ok(OpOutput::FileCreated {
        path: shown,
        bytes: content.len() as u64,
    })
}

fn is_symlink_loop(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn setup() -> (tempfile::TempDir, Sandbox, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join("Desktop")).unwrap();
        let (sb, _) = Sandbox::new(&["~/Desktop".into()], &HashMap::new(), home.clone());
        (tmp, sb, home)
    }
    const L: Limits = Limits {
        max_write_bytes: 16,
    };

    #[test]
    fn crea_y_no_pisa() {
        let (_t, sb, home) = setup();
        let r = create_file(&sb, &L, "escritorio/hola.txt", "hola", false).unwrap();
        assert_eq!(
            r,
            OpOutput::FileCreated {
                path: home
                    .join("Desktop/hola.txt")
                    .canonicalize()
                    .unwrap()
                    .display()
                    .to_string(),
                bytes: 4
            }
        );
        assert!(matches!(
            create_file(&sb, &L, "escritorio/hola.txt", "chau", false),
            Err(OpError::AlreadyExists(_))
        ));
        create_file(&sb, &L, "escritorio/hola.txt", "chau", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("Desktop/hola.txt")).unwrap(),
            "chau"
        );
    }

    #[test]
    fn limite_de_tamano() {
        let (_t, sb, _) = setup();
        assert!(matches!(
            create_file(&sb, &L, "escritorio/x", &"a".repeat(17), false),
            Err(OpError::TooLarge(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn no_sigue_symlink_final() {
        let (_t, sb, home) = setup();
        let afuera = home.join("afuera.txt");
        std::fs::write(&afuera, "original").unwrap();
        std::os::unix::fs::symlink(&afuera, home.join("Desktop/link.txt")).unwrap();
        assert!(create_file(&sb, &L, "escritorio/link.txt", "pwned", true).is_err());
        assert!(create_file(&sb, &L, "escritorio/link.txt", "pwned", false).is_err());
        assert_eq!(std::fs::read_to_string(&afuera).unwrap(), "original");
    }

    #[cfg(unix)]
    #[test]
    fn no_pisa_hardlink() {
        let (_t, sb, home) = setup();
        let afuera = home.join("afuera.txt");
        std::fs::write(&afuera, "original").unwrap();
        std::fs::hard_link(&afuera, home.join("Desktop/hl.txt")).unwrap();
        assert!(matches!(
            create_file(&sb, &L, "escritorio/hl.txt", "pwned", true),
            Err(OpError::PathNotAllowed(_))
        ));
        assert_eq!(std::fs::read_to_string(&afuera).unwrap(), "original");
    }
}
