//! Prints the current price of Energy. No key is needed.
//!
//! cargo run --example price

fn main() -> Result<(), trengy::Error> {
    let trengy = trengy::Trengy::new()?;
    let info = trengy.get_energy_info(false)?;
    // The price is in SUN per unit of Energy (1 TRX = 1 000 000 SUN).
    println!(
        "{} {} {}",
        info.is_system_active, info.energy_unit_price_in_sun, info.min_energy_order_amount
    );
    Ok(())
}
