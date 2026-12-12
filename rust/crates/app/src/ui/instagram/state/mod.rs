//! The Instagram screens' state without egui (`saved-state.ts`, `highlight-state.ts`, `profile-list-state.ts`):
//! plain structs and functions the views draw from and the tests drive.

pub mod highlight;
pub mod profile_list;
pub mod saved;

/// `n.toLocaleString("en-US")`: thousands set apart with commas ("1,230").
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
