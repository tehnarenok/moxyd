use moxyd_auth::Secret;

use super::print;
use crate::error::Result;

pub fn generate() -> Result<()> {
    print(&Secret::generate()?.to_base64())
}
