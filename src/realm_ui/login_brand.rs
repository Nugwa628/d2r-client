//! The mod sign-in backdrop and logo (`FrontendBrand`).

use d2r_ui::assets::{Assets, Files};
use d2r_ui::frontend::brand::FrontendBrand;

#[allow(dead_code)]
pub fn wrap_files(inner: Box<dyn Files>) -> Box<dyn Files> {
    inner
}

#[allow(dead_code)]
pub fn finalize(_assets: &Assets) {}

pub fn current() -> FrontendBrand {
    FrontendBrand::default()
}
