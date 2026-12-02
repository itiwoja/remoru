//! remoru-client（exe）。Slint の UI は M5 で入れる。

fn main() {
    println!(
        "remoru-client: protocol v{}",
        remoru_protocol::PROTOCOL_VERSION
    );
}
