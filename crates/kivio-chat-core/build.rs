fn main() {
    // Embed the shipped expert profiles so kivio-chat-core can sync built-in assistants
    // without depending on src-tauri's build script.
    let directory = std::path::Path::new("../../src-tauri/resources/experts");
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut experts = Vec::new();
    for entry in std::fs::read_dir(directory).expect("expert directory") {
        let path = entry.expect("expert entry").path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let bytes = std::fs::read(&path).expect("expert file");
            let expert: serde_json::Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("invalid expert {}: {error}", path.display()));
            experts.push(expert);
        }
    }
    experts.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(
        out.join("experts.json"),
        serde_json::to_vec(&experts).unwrap(),
    )
    .unwrap();
}
