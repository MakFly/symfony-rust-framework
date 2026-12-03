fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_tls)");
    println!("cargo::rustc-cfg=has_tls");
    symfony_container_codegen::generate_container_with_cfg(&["has_tls"]);
}
