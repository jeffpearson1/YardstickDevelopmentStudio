//! Names the executable in its version information, so the UAC prompt for a
//! live test says what is asking for elevation.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/branding/yardstick.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/branding/yardstick.ico")
        .set("ProductName", "Yardstick Development Studio")
        .set("FileDescription", "Yardstick Development Studio command line");
    if let Err(e) = res.compile() {
        println!("cargo:warning=could not embed the version information: {e}");
    }
}
