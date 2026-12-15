fn main() {
    println!("cargo:rerun-if-changed=artstorm.rc");
    println!("cargo:rerun-if-changed=../../assets/artstorm.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("artstorm.rc", embed_resource::NONE)
            .manifest_required()
            .expect("compile the ArtStorm Windows icon resource");
    }
}
