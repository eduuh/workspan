//! The packager and offline upgrade check must agree on exactly which bytes are trusted.
use ring::digest::{Context, SHA256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

pub fn sha256(mut reader: impl Read) -> io::Result<String> {
    let mut context = Context::new(&SHA256);
    let mut buf = [0; 16 * 1024];
    loop {
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        context.update(&buf[..count]);
    }
    Ok(context
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub fn verify(dir: &Path, target: &str, expected: &str) -> io::Result<Vec<String>> {
    let manifest = fs::read(dir.join(format!("checksums-{target}.txt")))?;
    if sha256(&manifest[..])? != expected {
        return Err(io::Error::other("release manifest digest mismatch"));
    }
    let mut checked = BTreeSet::new();
    for line in std::str::from_utf8(&manifest)
        .map_err(io::Error::other)?
        .lines()
    {
        let (digest, file) = line
            .split_once("  ")
            .ok_or_else(|| io::Error::other("invalid checksum entry"))?;
        let name = file.strip_prefix("./").unwrap_or(file);
        if !name.ends_with(&format!("-{target}.tar.xz"))
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            || !checked.insert(name.to_owned())
        {
            return Err(io::Error::other(
                "invalid, duplicate or wrong-platform archive",
            ));
        }
        let path = dir.join(name);
        if !path.symlink_metadata()?.is_file() || sha256(File::open(path)?)? != digest {
            return Err(io::Error::other(format!("archive digest mismatch: {name}")));
        }
    }
    for package in ["bn-cli", "bn-mcp"] {
        let required = format!("{package}-{target}.tar.xz");
        if !checked.contains(&required) {
            return Err(io::Error::other(format!("missing {required}")));
        }
    }
    Ok(checked.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_and_its_checksum_cannot_be_replaced_together() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("checksums-test.txt");
        let write = |content: &[u8]| {
            let mut body = String::new();
            for package in ["bn-cli", "bn-mcp"] {
                let file = format!("{package}-test.tar.xz");
                fs::write(dir.path().join(&file), content).unwrap();
                body.push_str(&format!("{}  ./{file}\n", sha256(content).unwrap()));
            }
            fs::write(&manifest, &body).unwrap();
            sha256(body.as_bytes()).unwrap()
        };
        let trusted = write(b"first build");
        assert!(verify(dir.path(), "test", &trusted).is_ok());
        fs::write(dir.path().join("bn-cli-test.tar.xz"), b"truncated").unwrap();
        assert!(verify(dir.path(), "test", &trusted).is_err());
        write(b"other build");
        assert!(verify(dir.path(), "test", &trusted).is_err());
    }
}
