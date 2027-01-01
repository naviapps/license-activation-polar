use std::fmt;

/// Which licenses an application accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
    /// Where the licenses are sold. Keep sandbox and production licenses in separate stores.
    pub environment: Environment,
    /// The ID of your organization.
    pub organization_id: String,
    /// The IDs of the license key benefits that belong to this application. The benefit of a
    /// license becomes its [`plan`](license_activation::State::plan).
    ///
    /// Licenses of other benefits are refused. If a benefit gets a new ID, add it and keep the
    /// old one.
    pub benefit_ids: Vec<String>,
    /// How Polar shows this device to you and the customer, such as the name of the computer.
    /// An empty name is shown as `Unknown device`.
    pub device_name: String,
}

impl Config {
    /// A configuration that [`Polar::new`](crate::Polar::new) checks.
    pub fn new(
        environment: Environment,
        organization_id: impl Into<String>,
        benefit_ids: impl IntoIterator<Item = impl Into<String>>,
        device_name: impl Into<String>,
    ) -> Self {
        Self {
            environment,
            organization_id: organization_id.into(),
            benefit_ids: benefit_ids.into_iter().map(Into::into).collect(),
            device_name: device_name.into(),
        }
    }

    pub(crate) fn check(&self) -> Result<(), ConfigError> {
        if !is_uuid(&self.organization_id) {
            return Err(ConfigError::OrganizationId);
        }
        if self.benefit_ids.is_empty() || !self.benefit_ids.iter().all(|id| is_uuid(id)) {
            return Err(ConfigError::BenefitIds);
        }
        Ok(())
    }

    /// The device name as Polar can show it. Customers choose the names of their computers.
    pub(crate) fn label(&self) -> String {
        match self.device_name.replace(char::is_control, " ").trim() {
            "" => "Unknown device".into(),
            name => name.into(),
        }
    }
}

/// A Polar environment. Each has its own organizations and licenses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Environment {
    /// Real purchases.
    Production,
    /// Test purchases.
    Sandbox,
}

impl Environment {
    pub(crate) fn origin(self) -> &'static str {
        match self {
            Self::Production => "https://api.polar.sh",
            Self::Sandbox => "https://sandbox-api.polar.sh",
        }
    }
}

/// Why a [`Config`] cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// The organization ID is not a lowercase UUID.
    OrganizationId,
    /// There are no benefit IDs, or one of them is not a lowercase UUID.
    BenefitIds,
    /// The system offers no TLS for the HTTP client.
    HttpClient,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OrganizationId => "the organization ID must be a lowercase UUID",
            Self::BenefitIds => "the benefit IDs must be one or more lowercase UUIDs",
            Self::HttpClient => "the HTTP client could not be created",
        })
    }
}

impl std::error::Error for ConfigError {}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mistakes_are_found_before_a_customer_does() {
        let id = "11111111-1111-4111-8111-111111111111";
        let config = Config {
            environment: Environment::Sandbox,
            organization_id: id.into(),
            benefit_ids: vec![id.into()],
            device_name: "Mac".into(),
        };
        assert_eq!(config.check(), Ok(()));
        let upper = "AAAAAAAA-1111-4111-8111-111111111111";
        for wrong in [
            "",
            "my-organization",
            upper,
            &id.replace('-', "1"),
            &id[1..],
        ] {
            let mut config = config.clone();
            config.organization_id = wrong.into();
            assert_eq!(config.check(), Err(ConfigError::OrganizationId));
            config.organization_id = id.into();
            config.benefit_ids.push(wrong.into());
            assert_eq!(config.check(), Err(ConfigError::BenefitIds));
        }
        let none = Config {
            benefit_ids: Vec::new(),
            ..config.clone()
        };
        assert_eq!(none.check(), Err(ConfigError::BenefitIds));
    }

    #[test]
    fn every_computer_has_a_name() {
        for (name, label) in [
            (" Anna's Mac\n", "Anna's Mac"),
            ("Anna\tMac", "Anna Mac"),
            ("\0", "Unknown device"),
        ] {
            let config = Config::new(Environment::Sandbox, "", [""; 0], name);
            assert_eq!(config.label(), label);
        }
    }
}
