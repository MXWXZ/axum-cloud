use axum_cloud::response_build::generate_response;

fn main() {
    println!("cargo:rerun-if-changed=response");
    generate_response("", "response", "response.rs").unwrap();
}
