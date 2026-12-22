fn main() {
    // The version and the relay are baked in from the environment.
    println!("cargo:rerun-if-env-changed=NEWHELP_VERSION");
    println!("cargo:rerun-if-env-changed=NEWHELP_RELAY");
}
