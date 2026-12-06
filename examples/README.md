# Example configurations

Ready-made configurations for typical deployments. Copy one of them as `config.toml` (with the
Debian package to `/etc/omega/config.toml`), adapt the values containing `example.org`, `REPLACE`
and the memory sizes, and start the proxy. All settings with explanations are in
[`config.example.toml`](../config.example.toml). German versions with the same settings are in
[`de/`](de/README.md).

| File | For | Sign-in | New accounts | HTTPS | Mail |
|---|---|---|---|---|---|
| [`homelab-password.toml`](homelab-password.toml) | one machine on the home network | password, optionally app | self-registration | no | no |
| [`homelab-https-mail.toml`](homelab-https-mail.toml) | one machine, reachable from outside | passkey, app, link by mail | self-registration, address confirmed by mail | yes | mail provider with authentication |
| [`ldap.toml`](ldap.toml) | organisation with a directory | passkey, app, link by mail | first sign-in with the directory password | yes | internal relay |
| [`team-multiple-machines.toml`](team-multiple-machines.toml) | team with two GPU servers | passkey, app | administrators only, with an initial password | yes | no |

To show the interface in English, add `language = "en"` at the top; every person can also choose
their own language under "Account & security".

## First start

`first_admin` is always an administrator. With `registration = "local"` this account registers
first on the sign-in page ("Register"), nobody else before it. With `"ldap"` it signs in with the
password from the directory. With `"none"` it gets an initial password on the command line:

```sh
omega-proxy -c config.toml user password admin   # password from standard input
```

## HTTPS with Caddy

Passkeys and the secure session cookie need HTTPS. Caddy obtains the certificate by itself and
appends the client address to `X-Forwarded-For`, which the proxy needs for locking after failed
attempts:

```caddyfile
ai.example.org {
	reverse_proxy 127.0.0.1:8000
}
```

On a home network without a public name, `tls internal` works; then every browser must trust
Caddy's certificate authority. Without HTTPS, `homelab-password.toml` remains.
