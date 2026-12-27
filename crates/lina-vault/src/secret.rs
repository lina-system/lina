// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Values that must not reach a log, a record, a screen or a model.

/// One value. It has no `Debug`, `Display` or `Clone`, so a type that holds it cannot derive them
/// and code that would print or copy it does not compile.
///
/// ```compile_fail,E0277
/// println!("{:?}", lina_vault::sdk::Secret::new("value".to_owned()));
/// ```
///
/// ```compile_fail,E0277
/// println!("{}", lina_vault::sdk::Secret::new("value".to_owned()));
/// ```
///
/// ```compile_fail,E0599
/// let copy = lina_vault::sdk::Secret::new("value".to_owned()).clone();
/// ```
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The value itself, for the one call that types it into the form.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// What a sign-in form takes. The account's name is as private as its password.
pub struct SignInValues {
    pub account: Secret,
    pub password: Secret,
    pub one_time_code: Option<Secret>,
}
