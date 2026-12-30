//! Select a published package for this installation and verify it before use.
use crate::{engines, store, updates};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(serde::Deserialize)]
pub(crate) struct Asset {
    name: String,
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

pub(crate) struct Package {
    url: String,
    name: String,
    size: u64,
    sha256: String,
}

fn suffix() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") if store::portable_dir().is_some() => Ok("windows-x64-portable.zip"),
        ("windows", "x86_64") => Ok("setup.exe"),
        ("macos", "x86_64" | "aarch64") => Ok("macos-universal.dmg"),
        ("linux", "x86_64") => Ok("linux-x86_64.tar.gz"),
        ("linux", "aarch64") => Ok("linux-aarch64.tar.gz"),
        _ => Err("No package for this platform.".into()),
    }
}

impl Package {
    pub(crate) fn for_release(tag: &str, assets: &[Asset]) -> Result<Self, String> {
        let version = tag.strip_prefix('v').filter(|s| updates::version(s).is_some()).ok_or("Invalid release tag.")?;
        let name = format!("tabula-{version}-{}", suffix()?);
        let asset = assets.iter().find(|a| a.name == name).ok_or("No matching package.")?;
        if !(1..=512 * 1024 * 1024).contains(&asset.size) {
            return Err("Invalid package size.".into());
        }
        let digest = asset
            .digest
            .as_deref()
            .and_then(|s| s.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("No valid SHA-256 checksum for this package.")?;
        Ok(Self {
            url: format!("https://github.com/mastomii/tabula/releases/download/{tag}/{name}"),
            name,
            size: asset.size,
            sha256: digest.to_ascii_lowercase(),
        })
    }

    fn verify_stream(
        &self,
        mut input: impl Read,
        mut output: impl Write,
        mut progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<(), String> {
        let mut hash = Sha256::new();
        let mut bytes = 0;
        let mut buf = vec![0; 64 * 1024];
        loop {
            let n = input.read(&mut buf).map_err(|_| "Could not read the update package.")?;
            if n == 0 {
                break;
            }
            bytes += n as u64;
            if bytes > self.size {
                return Err("The update is larger than expected.".into());
            }
            hash.update(&buf[..n]);
            output.write_all(&buf[..n]).map_err(|_| "Could not save the update package.")?;
            if !progress(bytes, self.size) {
                return Err("Download cancelled.".into());
            }
        }
        if bytes != self.size || format!("{:x}", hash.finalize()) != self.sha256 {
            return Err("Update verification failed. Check for updates again.".into());
        }
        Ok(())
    }

    fn verify_file(&self, path: &Path) -> Result<(), String> {
        let metadata = path.symlink_metadata().map_err(|_| "Update package not found.")?;
        if !metadata.is_file() || metadata.len() != self.size {
            return Err("Invalid update package.".into());
        }
        let file = File::open(path).map_err(|_| "Could not open the update package.")?;
        self.verify_stream(file, std::io::sink(), |_, _| true)
    }

    fn save(&self, path: &Path, input: impl Read, progress: impl FnMut(u64, u64) -> bool) -> Result<(), String> {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).map_err(|_| "Could not create a temporary file.")?;
        let temp = path.with_extension(format!("{:016x}.part", u64::from_ne_bytes(nonce)));
        let mut file = File::create_new(&temp).map_err(|_| "Could not create the download file.")?;
        let result = self.verify_stream(input, &mut file, progress);
        drop(file);
        let result = result.and_then(|()| fs::rename(&temp, path).map_err(|_| "Could not finish the download.".into()));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    pub(crate) fn download(&self, progress: impl FnMut(u64, u64) -> bool) -> Result<PathBuf, String> {
        self.download_into(&store::data_dir().join("updates"), progress)
    }

    fn download_into(&self, dir: &Path, mut progress: impl FnMut(u64, u64) -> bool) -> Result<PathBuf, String> {
        fs::create_dir_all(dir).map_err(|_| "Could not create the updates folder.")?;
        let path = dir.join(&self.name);
        if self.verify_file(&path).is_ok() {
            return if progress(self.size, self.size) { Ok(path) } else { Err("Download cancelled.".into()) };
        }
        let response = engines::util::http().get(&self.url).call().map_err(|_| "Could not download the update.")?;
        self.save(&path, response.into_reader(), progress)?;
        Ok(path)
    }

    /// Only invoked from the user's Install action. Archives require manual extraction.
    pub(crate) fn install(&self, path: &Path) -> Result<(), String> {
        if path != store::data_dir().join("updates").join(&self.name) {
            return Err("Unexpected update location.".into());
        }
        self.verify_file(path)?;
        let mut command = match std::env::consts::OS {
            "windows" if self.name.ends_with(".exe") => Command::new(path),
            os => {
                let mut command = Command::new(match os {
                    "windows" => "explorer.exe",
                    "macos" => "open",
                    _ => "xdg-open",
                });
                command.arg(path);
                command
            }
        };
        command.spawn().map_err(|e| format!("Could not open the update. {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset() -> Asset {
        Asset {
            name: format!("tabula-1.2.3-{}", suffix().unwrap()),
            size: 3,
            digest: Some(format!("sha256:{:x}", Sha256::digest(b"abc"))),
        }
    }

    #[test]
    fn package_requires_exact_name_tag_size_and_digest() {
        let mut a = asset();
        let select = |a: &Asset| Package::for_release("v1.2.3", std::slice::from_ref(a));
        assert_eq!(
            select(&a).unwrap().url,
            format!("https://github.com/mastomii/tabula/releases/download/v1.2.3/{}", a.name)
        );
        assert!(Package::for_release("v1.2.3/../other", &[asset()]).is_err());
        a.name.push_str(".bad");
        assert!(select(&a).is_err());
        let mut a = asset();
        a.size = u64::MAX;
        assert!(select(&a).is_err());
        a.size = 3;
        a.digest = None;
        assert!(select(&a).is_err());
        a.digest = Some("sha256:00".into());
        assert!(select(&a).is_err());
    }

    fn scratch() -> PathBuf {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        let dir = std::env::temp_dir().join(format!("tabula-update-{}", u64::from_ne_bytes(nonce)));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn only_verified_downloads_reach_the_cache() {
        let package = Package::for_release("v1.2.3", &[asset()]).unwrap();
        let dir = scratch();
        let path = dir.join(&package.name);
        for data in ["ab", "bad", "abcd"] {
            assert!(package.save(&path, data.as_bytes(), |_, _| true).is_err());
        }
        assert!(package.save(&path, &b"abc"[..], |_, _| false).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        package.save(&path, &b"abc"[..], |done, total| done == 3 && total == 3).unwrap();
        assert_eq!(package.download_into(&dir, |_, _| true).unwrap(), path);
        fs::write(&path, b"xyz").unwrap();
        assert!(package.verify_file(&path).is_err());
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[ignore = "downloads the latest public release into an isolated temporary directory"]
    fn live_download_package() {
        #[derive(serde::Deserialize)]
        struct Latest {
            tag_name: String,
            assets: Vec<Asset>,
        }
        let response =
            engines::util::http().get("https://api.github.com/repos/mastomii/tabula/releases/latest").call().unwrap();
        let latest: Latest = serde_json::from_reader(response.into_reader().take(1_048_576)).unwrap();
        let package = Package::for_release(&latest.tag_name, &latest.assets).unwrap();
        let dir = scratch();
        let path = package.download_into(&dir, |_, _| true).unwrap();
        package.verify_file(&path).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
