//! Gives helper.exe its icons, manifest and version information.

use std::{env, fs, path::Path};

const DESCRIPTION: &str = "NewHelp";
const FILE_NAME: &str = "helper.exe";

/// Version 6 of the common controls, sharp text at every scaling, no request
/// for administrator rights (the program asks when it needs them), and the
/// Windows versions it knows: without them Windows reports itself as Windows 8.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="NewHelp.Helper" version="1.0.0.0" processorArchitecture="*"/>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=NEWHELP_VERSION");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // The program runs from the downloads folder, also with administrator
        // rights: the DLLs it needs come from Windows, not from that folder.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // The manifest is in the resources.
        println!("cargo:rustc-link-arg=/MANIFEST:NO");
    }
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    // A path in the script, which has its own meaning for a backslash.
    let quoted = |path: &Path| path.display().to_string().replace('\\', r"\\");
    let icon = |name| {
        let path = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../winui/assets").join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        quoted(&path)
    };
    let manifest = out.join("program.manifest");
    fs::write(&manifest, MANIFEST).expect("write the manifest");
    let version = env::var("NEWHELP_VERSION").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "0.0.0".into());
    // Checks what goes into the script, too. Windows has 16 bits for each number.
    let numbers: Vec<u16> = version.split('.').map(|n| n.parse().unwrap_or_else(|_| invalid(&version))).collect();
    let [major, minor, patch] = numbers[..] else { invalid(&version) };
    let (commas, dots) = (format!("{major},{minor},{patch},0"), format!("{major}.{minor}.{patch}.0"));
    // The windows load the icons by their numbers: 1, and 2 while someone is
    // connected. 24 is a manifest. English (US), Unicode.
    let script = format!(
        r#"#pragma code_page(65001)
LANGUAGE 9, 1
1 ICON "{icon}"
2 ICON "{connected}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEFLAGSMASK 0x3f
FILEOS 0x40004
FILETYPE 1
{{
    BLOCK "StringFileInfo"
    {{
        BLOCK "040904B0"
        {{
            VALUE "FileDescription", "{DESCRIPTION}"
            VALUE "FileVersion", "{dots}"
            VALUE "OriginalFilename", "{FILE_NAME}"
            VALUE "ProductName", "NewHelp"
            VALUE "ProductVersion", "{dots}"
        }}
    }}
    BLOCK "VarFileInfo"
    {{
        VALUE "Translation", 0x409, 1200
    }}
}}
"#,
        icon = icon("newhelp.ico"),
        connected = icon("newhelp-connected.ico"),
        manifest = quoted(&manifest),
    );
    let rc = out.join("program.rc");
    fs::write(&rc, script).expect("write the resource script");
    // The tests get them too: they look at the same windows.
    embed_resource::compile_for_everything(&rc, embed_resource::NONE)
        .manifest_required()
        .expect("compile the resources");
}

fn invalid(version: &str) -> ! {
    panic!("NEWHELP_VERSION {version:?}: want major.minor.patch, three numbers 0-65535")
}
