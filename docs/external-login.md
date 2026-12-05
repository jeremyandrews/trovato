# External login

Install and enable `trovato_oidc_login`. Set the public site URL to the
HTTPS address visitors use. The provider sends the browser back to
`https://YOUR_SITE/user/external/PROVIDER/callback`. Register this exact
address with the provider. Set `COOKIE_SAME_SITE=lax` and restart the kernel so the browser sends its session cookie on the provider’s top level callback. Keep a working local administrator account during setup.

Visit `/admin/config/external-login` as an administrator with the
**Configure external login providers** permission. Choose a preset. For a
custom provider, open that page with a slash and a unique provider identifier
appended. Use up to 29 lowercase letters, digits and underscores. Keep the identifier
stable. Enter the client ID, the name of its secret environment variable and
the scopes. Set the label and button text, enable the provider and save.
Supply the variable to each kernel process before starting it. Its name must
begin with `TROVATO_OIDC_`.

## Google

Create a web application OAuth client in Google Cloud, configure its consent
screen and register `https://YOUR_SITE/user/external/google/callback` as an
authorized redirect URI. Set `TROVATO_OIDC_GOOGLE_SECRET` on the server to
the client secret. In the Google preset enter the client ID and this variable
name. Keep the issuer `https://accounts.google.com` and scopes
`openid profile email`. [Google OpenID Connect setup](https://developers.google.com/identity/openid-connect/openid-connect)

## Keycloak

In the intended realm, create an OpenID Connect client. Enable client
authentication and the standard flow. Set the valid redirect URI to
`https://YOUR_SITE/user/external/keycloak/callback`. Copy the secret from the
client credentials page into `TROVATO_OIDC_KEYCLOAK_SECRET` on the server.
In the Keycloak preset enter that variable name, the client ID and the realm
issuer, for example `https://login.example.org/realms/staff`. The issuer
must match the discovery document exactly. [Keycloak administration guide](https://www.keycloak.org/docs/latest/server_admin/index.html)

## Other providers

The Microsoft preset takes a tenant specific issuer. Replace the tenant
placeholder before enabling it. The GitLab preset uses `https://gitlab.com`.
For self hosted GitLab, enter its HTTPS issuer. If the server is on a private network, add its hostname and port to the operator setting, for example `PLUGIN_HTTP_PRIVATE_ALLOW=trovato_oidc_login@gitlab.example.org:443`. Linked accounts use the
subject, so changing a GitLab username preserves the link.

GitHub, LinkedIn and Facebook presets use explicit OAuth2 endpoints. For a
custom OAuth2 provider, enter its authorization, token and userinfo URLs and
the top level JSON claim names for subject, display name, email and verified
email. Use a permanent account identifier for the subject. Only boolean
`true` asserts verification. An absent email can be entered at registration.

## Account policy

An existing identity link takes precedence. A matching verified email can
link an existing account automatically when the administrator enables
**Trust verified email for account linking**. Otherwise the visitor proves
ownership by signing in locally. A new visitor completes the site's
registration form with their provider identity in place of a local password. The site applies its required fields and terms and follows its normal
activation or approval process. Account holders manage their links under
**My account**, **Linked accounts**.

The default discards provider tokens after verification. To retain refresh
tokens, provide `TROVATO_EXTERNAL_TOKEN_KEY` as a URL safe base64 encoding
of 32 random bytes without padding on every server. Enable **Save encrypted
refresh tokens** and configure the provider to issue refresh tokens. Keep
the encryption key with the deployment secrets.

Mapping provider groups to site roles is a follow up.
