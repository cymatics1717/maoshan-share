fn main() {
    let ui = concat!(env!("CARGO_MANIFEST_DIR"), "/../desktop/ui/main.slint");
    slint_build::compile(ui).unwrap();
}
