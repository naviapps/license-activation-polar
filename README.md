# License Activation Polar

[Polar](https://polar.sh/) license keys for desktop applications, as a provider for
[license-activation](https://github.com/naviapps/license-activation).

- **No secrets.** It uses Polar's public endpoints for customers. Your application never contains an
  access token.
- **Only your product.** It accepts the keys of the benefits that you list. A key for another
  product of your organization gives its seat back.
- **Honest about failures.** After every error you know whether Polar may have applied the request.

## Usage

```sh
cargo add license-activation license-activation-polar
```

Create the client once. It needs a [Tokio](https://tokio.rs/) runtime:

```rust
use license_activation_polar::{Config, ConfigError, Environment, Polar};

fn polar() -> Result<Polar, ConfigError> {
    Polar::new(Config::new(
        Environment::Sandbox,
        "11111111-1111-4111-8111-111111111111", // your organization
        ["22222222-2222-4222-8222-222222222222"], // your license key benefits
        "Anna's MacBook", // the name of this computer
    ))
}
```

Then answer the requests of the license:

```rust,no_run
use std::sync::Mutex;

use license_activation::{Error, License};
use license_activation_polar::Polar;

async fn activate(license: &Mutex<License>, polar: &Polar, key: &str) -> Result<(), Error> {
    let request = license.lock().unwrap().activate(key)?;
    let answer = polar.send(request.kind()).await;
    license.lock().unwrap().complete(request, answer)
}
```

`License::state` then has the ID of the benefit as its `plan`. The
[license-activation README](https://github.com/naviapps/license-activation#readme) shows how to save
the license, check it regularly and deactivate it.

## Set up Polar

1. Create a license key benefit with **Limit Activations** turned on, and add it to your product.
   Polar refuses to activate keys without a limit. Also turn on **Enable user to deactivate instances
   via Polar**, so that customers can remove a lost device in the Customer Portal.
2. Copy the ID of the benefit, and of your organization from **Settings → General**, into `Config`. If
   the benefit will get a new ID, as with Pricing as Code, first release an application that lists
   both IDs. Older installations refuse the new keys.
3. Test with `Environment::Sandbox`, which has its own organizations, benefits and keys. Keep its
   licenses in a separate store. Automated tests need no server: `License::complete` takes any
   answer that you make up.

## Requests

- A request takes at most a minute and is not retried. After a failure, `refresh_if_due` checks or
  deactivates again later, but never activates.
- Use `send_until` to cancel a request. Dropping the future of `send` loses what is known about it.
- HTTPS uses the certificates and proxy settings of the system.

## When something goes wrong

- **An activation was interrupted**: Polar may have added the device to the key. Remove it in the
  Customer Portal or in your Polar dashboard if it is there, then call
  `License::confirm_not_activated` and activate the key again.
- **The device was removed in Polar**: checks fail with `InvalidLicense`. Call `License::deactivate`,
  which succeeds, then activate the key again.
- **The key was rotated**: checks fail with `InvalidLicense`, because Polar no longer knows the old
  key, but the device stays. Call `License::deactivate`, which fails in the same way. Then remove the
  device in Polar, call `License::confirm_deactivated` and activate the new key.

## Development

Run `mise run check` with [mise](https://mise.jdx.dev/). The tests use a server on your computer and
never contact Polar.

## License

[MIT](https://github.com/naviapps/license-activation-polar/blob/main/LICENSE)
