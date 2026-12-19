//! GOG's install scripts (`goggame-<id>.script`) for Windows games.
//!
//! GOG Galaxy runs these after copying the files. Most games need only the
//! registry values (Diablo, for one, finds its data through
//! `HKLM\Software\Blizzard Entertainment\Archives\DiabloInstall`), so those
//! are turned into a `.reg` file and imported into the game's Wine prefix.
//!
//! Deliberately limited, because the script is untrusted input:
//! * Only `setRegistry`; `Execute` actions (arbitrary programs, often "as
//!   admin") are never run.
//! * Only keys under `HKCU\Software\` and `HKLM\Software\`.
//! * Values are never deleted (`deleteSubkeys` is ignored).
//! * Strings are escaped; binary data must decode cleanly or the value is
//!   skipped.

use std::path::Path;

use serde::Deserialize;

#[derive(Deserialize)]
struct Script {
    #[serde(default)]
    actions: Vec<Action>,
}

#[derive(Deserialize)]
struct Action {
    #[serde(default)]
    install: Option<Install>,
}

#[derive(Deserialize)]
struct Install {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    arguments: Option<RegArgs>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegArgs {
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    subkey: Option<String>,
    #[serde(default)]
    value_name: Option<String>,
    #[serde(default)]
    value_data: Option<String>,
    #[serde(default)]
    value_type: Option<String>,
}

const MAX_SCRIPT: u64 = 1024 * 1024;

/// The registry part of a game's install script as `.reg` text, or `None`
/// if there's no script or nothing to apply. `{app}` becomes the game folder
/// as Wine sees it (`Z:\…`).
pub fn registry_file(dir: &Path, id: u64) -> Option<String> {
    let path = dir.join(format!("goggame-{id}.script"));
    if std::fs::metadata(&path).ok()?.len() > MAX_SCRIPT {
        return None;
    }
    let script: Script = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let app = wine_path(dir)?;
    let mut out = String::from("Windows Registry Editor Version 5.00\r\n");
    let mut any = false;
    for action in &script.actions {
        let Some(install) = &action.install else {
            continue;
        };
        if install.action.as_deref() != Some("setRegistry") {
            continue;
        }
        let Some(args) = &install.arguments else {
            continue;
        };
        for key in keys(args) {
            out.push_str(&format!("\r\n[{key}]\r\n"));
            if let Some(line) = value_line(args, &app) {
                out.push_str(&line);
                out.push_str("\r\n");
            }
            any = true;
        }
    }
    any.then_some(out)
}

/// The full key path(s) to write. HKLM values are written to the 32-bit view
/// (`Wow6432Node`) too: GOG's games are mostly 32-bit and read from there.
fn keys(args: &RegArgs) -> Vec<String> {
    let root = match args.root.as_deref() {
        Some("HKCU") => "HKEY_CURRENT_USER",
        Some("HKLM") => "HKEY_LOCAL_MACHINE",
        _ => return Vec::new(),
    };
    let Some(subkey) = args.subkey.as_deref() else {
        return Vec::new();
    };
    let parts: Vec<&str> = subkey.split('\\').collect();
    let safe = parts.len() >= 2
        && parts[0].eq_ignore_ascii_case("Software")
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 255 && !p.contains(['[', ']', '\r', '\n', '"']));
    if !safe {
        return Vec::new();
    }
    let mut keys = vec![format!("{root}\\{subkey}")];
    if root == "HKEY_LOCAL_MACHINE" && !parts[1].eq_ignore_ascii_case("Wow6432Node") {
        keys.push(format!(
            "{root}\\Software\\Wow6432Node\\{}",
            parts[1..].join("\\")
        ));
    }
    keys
}

/// One `"name"=value` line, or `None` for a key-only action or a value we
/// won't write.
fn value_line(args: &RegArgs, app: &str) -> Option<String> {
    let name = args.value_name.as_deref()?;
    if name.len() > 255 || name.contains(['\r', '\n']) {
        return None;
    }
    let data = args.value_data.as_deref().unwrap_or("");
    let value = match args.value_type.as_deref()? {
        "string" => format!("\"{}\"", escape(&data.replace("{app}", app))),
        "dword" => format!("dword:{:08x}", data.trim().parse::<u32>().ok()?),
        "binary" => {
            let bytes = decode_binary(data)?;
            let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
            format!("hex:{}", hex.join(","))
        }
        _ => return None,
    };
    Some(format!("\"{}\"={value}", escape(name)))
}

fn escape(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .flat_map(|c| match c {
            '\\' => vec!['\\', '\\'],
            '"' => vec!['\\', '"'],
            c => vec![c],
        })
        .collect()
}

/// GOG stores binary values as base64 of a hex string.
fn decode_binary(data: &str) -> Option<Vec<u8>> {
    let text = base64_decode(data.trim())?;
    let text = std::str::from_utf8(&text).ok()?;
    if text.len() % 2 != 0 || text.len() > 64 * 1024 {
        return None;
    }
    hex::decode(text).ok()
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.chunks(4) {
        if chunk.len() == 1 {
            return None;
        }
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        out.extend_from_slice(&acc.to_be_bytes()[1..chunk.len()]);
    }
    Some(out)
}

/// `/run/media/x/Game` → `Z:\run\media\x\Game` (Wine maps `/` to Z:).
fn wine_path(dir: &Path) -> Option<String> {
    let s = dir.to_str()?;
    if !s.starts_with('/') {
        return None;
    }
    Some(format!("Z:{}", s.replace('/', "\\")))
}

/// `.reg` text as Windows expects it for a "version 5.00" file: UTF-16LE
/// with a byte-order mark.
pub fn utf16_bytes(text: &str) -> Vec<u8> {
    let mut out = vec![0xff, 0xfe];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diablo_style_script() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Diablo Hellfire");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("goggame-5.script"),
            r#"{"actions":[
              {"install":{"action":"setRegistry","arguments":{"root":"HKLM","subkey":"Software\\Blizzard Entertainment\\Archives","valueName":"DiabloInstall","valueData":"{app}\\","valueType":"string"}}},
              {"install":{"action":"setRegistry","arguments":{"deleteSubkeys":true,"root":"HKCU","subkey":"Software\\Blizzard Entertainment\\Diablo","valueName":"Gamma Correction","valueData":"100","valueType":"dword"}}},
              {"install":{"action":"setRegistry","arguments":{"root":"HKCU","subkey":"Software\\Battle.net\\D1"}}},
              {"install":{"action":"setRegistry","arguments":{"root":"HKLM","subkey":"Software\\X","valueName":"Path","valueData":"NjQwMDcwMDA=","valueType":"binary"}}},
              {"install":{"action":"Execute","arguments":{"executable":"{app}/directplay.cmd","runAsAdmin":true}}},
              {"install":{"action":"setRegistry","arguments":{"root":"HKLM","subkey":"System\\CurrentControlSet\\Services","valueName":"Evil","valueData":"1","valueType":"dword"}}},
              {"install":{"action":"setRegistry","arguments":{"root":"HKCU","subkey":"Software\\A]\r\n[HKEY_LOCAL_MACHINE\\System","valueName":"x","valueData":"1","valueType":"dword"}}}
            ]}"#,
        )
        .unwrap();
        let reg = registry_file(&dir, 5).unwrap();
        let app = format!("Z:{}\\\\", dir.to_str().unwrap().replace('/', "\\\\"));
        assert!(reg.contains(&format!(
            "[HKEY_LOCAL_MACHINE\\Software\\Blizzard Entertainment\\Archives]\r\n\"DiabloInstall\"=\"{app}\""
        )));
        assert!(reg.contains(
            "[HKEY_LOCAL_MACHINE\\Software\\Wow6432Node\\Blizzard Entertainment\\Archives]"
        ));
        assert!(reg.contains("\"Gamma Correction\"=dword:00000064"));
        assert!(reg.contains("[HKEY_CURRENT_USER\\Software\\Battle.net\\D1]\r\n"));
        assert!(reg.contains("\"Path\"=hex:64,00,70,00"));
        assert!(!reg.contains("directplay"));
        assert!(!reg.contains("CurrentControlSet"));
        assert!(!reg.contains("System"), "injected key is refused");
    }

    #[test]
    fn no_script_means_nothing_to_do() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(registry_file(tmp.path(), 1).is_none());
    }

    #[test]
    fn base64() {
        assert_eq!(base64_decode("NjQwMDcwMDA=").unwrap(), b"64007000");
        assert_eq!(base64_decode("YQ").unwrap(), b"a");
        assert!(base64_decode("@@@@").is_none());
    }
}
