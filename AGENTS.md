# License Activation Polar

Follow the public contract in [README.md](README.md) and in the doc comments of
[src/lib.rs](src/lib.rs).

This crate only talks to Polar. Storage, access decisions and offline grace belong to
license-activation.

Never put an access token into this crate. Accept only the configured organization and benefits, and
never send a license of another issuer.

Do not pin a version of the Polar API. Polar removes it while installed applications still use it.

Never report that nothing changed unless Polar said so or the request was not sent. A 404 is not a
successful deactivation unless the key itself still exists. An answer without an API version is not
from Polar and proves nothing.

Test with the local server in [src/client/tests.rs](src/client/tests.rs). Never use real licenses or
customers.

Use `mise run check`. It lints the code of every platform but tests only the current one. Report
which platforms you ran.

Create version tags and releases only when asked. For a release, update the version in `Cargo.toml`
and `Cargo.lock`, commit to `main` and push a matching tag such as `v0.2.0`. The Release workflow
publishes it.

Write maintained code, comments and documentation in English.
