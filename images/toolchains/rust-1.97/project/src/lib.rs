//! Counts words with a C function and shouts with a procedural macro.

unsafe extern "C" {
    fn count_words(text: *const u8, length: usize) -> usize;
}

pub const GREETING: &str = shout::shout!("a box in a box");

pub fn count(text: &str) -> usize {
    // SAFETY: the pointer and the length describe one string.
    unsafe { count_words(text.as_ptr(), text.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_each_word() {
        assert_eq!(count("a box in a box"), 5);
    }

    #[test]
    fn the_macro_ran_at_compile_time() {
        assert_eq!(GREETING, "A BOX IN A BOX");
    }
}
