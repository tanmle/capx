#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

pub fn is_enabled() -> bool {
    #[cfg(windows)]
    {
        crate::registry::has_value(RUN_KEY, "CapX")
    }
    #[cfg(target_os = "macos")]
    {
        macos_plist_path().map(|p| p.exists()).unwrap_or(false)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

pub fn set_enabled(enable: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        if enable {
            let exe = std::env::current_exe()?;
            crate::registry::set_string(RUN_KEY, Some("CapX"), &format!("\"{}\"", exe.display()))?;
        } else {
            let _ = crate::registry::delete_value(RUN_KEY, "CapX");
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let Some(plist) = macos_plist_path() else {
            anyhow::bail!("Could not resolve ~/Library/LaunchAgents");
        };
        if enable {
            let exe = std::env::current_exe()?;
            if let Some(parent) = plist.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let content = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>vn.myday.capx</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>tray</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#,
                exe.display()
            );
            std::fs::write(plist, content)?;
        } else if plist.exists() {
            std::fs::remove_file(plist)?;
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = enable;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn macos_plist_path() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(|home| {
        std::path::PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join("vn.myday.capx.plist")
    })
}
