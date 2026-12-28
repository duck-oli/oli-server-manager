//! What the manager's build gives its exe, the launcher's gets too.

#[path = "../manager/build.rs"]
mod shared;

fn main() {
    shared::main();
}
