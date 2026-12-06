use std::env;
use std::process::ExitCode;

fn greeting(name: &str) -> String {
    format!("Hello, {name}!")
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => println!("{}", greeting("world")),
        [flag] if flag == "-h" || flag == "--help" => {
            println!("usage: {{project_name}} [NAME]");
        }
        [name] => println!("{}", greeting(name)),
        _ => {
            eprintln!("usage: {{project_name}} [NAME]");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greets() {
        assert_eq!(greeting("ez"), "Hello, ez!");
    }
}
