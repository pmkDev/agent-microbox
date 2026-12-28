use proc_macro::TokenStream;

/// The string literal in capitals.
#[proc_macro]
pub fn shout(literal: TokenStream) -> TokenStream {
    literal.to_string().to_uppercase().parse().unwrap()
}
