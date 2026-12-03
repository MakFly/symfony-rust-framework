// A secret has no `Display`: it cannot be formatted into a message.
use symfony_config::Secret;

fn main() {
    let key = Secret::new(String::from("value"));
    println!("{}", key);
}
