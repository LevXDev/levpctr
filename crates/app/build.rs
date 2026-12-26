fn main() {
    println!("cargo:rerun-if-changed=../../assets/levpctr.ico");
    println!("cargo:rerun-if-changed=../../assets/logo.png");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/levpctr.ico");
    res.set("ProductName", "LevPCTR");
    res.set("FileDescription", "LevPCTR — 1080p 60fps Zero-Lag Remote Desktop");
    res.set("CompanyName", "Levser");
    res.set("LegalCopyright", "MIT");
    res.set("OriginalFilename", "LevPCTR.exe");
    res.set_manifest(
        r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
<requestedExecutionLevel level="asInvoker" uiAccess="false"/>
</requestedPrivileges></security></trustInfo>
<compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
<supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
</application></compatibility></assembly>"#,
    );
    res.compile().expect("failed to compile LevPCTR resources");
}
