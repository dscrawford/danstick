use danstick_core::{emit, sdl, xbox};
fn main() {
    let b = xbox::bindings();
    let s = sdl::stick_fields(&xbox::axis_codes(), &b, Some(&xbox::spans()));
    let id = emit::Identity {
        bustype: 3,
        vendor: 0x045e,
        product: 0x028e,
        version: 1,
    };
    println!("{}", emit::sdl_line_for(1, id, &b, Some(&s)));
}
