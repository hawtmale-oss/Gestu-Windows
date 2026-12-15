//! Read-only diagnostic. No model path or local server required.
fn main() -> Result<(), String> {
    let hardware = gestu_model_fit::hardware::detect(true)?;
    println!("{}", hardware.summary(1536));
    Ok(())
}
