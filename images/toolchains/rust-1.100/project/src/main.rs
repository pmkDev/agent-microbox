fn main() {
    println!(
        "{}: {} words",
        words::GREETING,
        words::count(words::GREETING)
    );
}
