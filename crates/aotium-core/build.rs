#[path = "../../build-support/platform.rs"]
mod platform;

fn main() {
    platform::require_gnu_linux_target();
}
