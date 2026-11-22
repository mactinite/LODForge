//! Prints the C++ header of the instance file layout constants for LODForge Runtime
//! (`lodforge_instances::format_header::cpp_header`):
//! `cargo run -p lodforge-instances --example format_header > InstanceFormat.h`.

fn main() {
    print!("{}", lodforge_instances::format_header::cpp_header());
}
