# Behind the corporate firewall

*Draft. Not published.*

Many companies inspect HTTPS traffic with a proxy that re-signs every connection
with a corporate root certificate. Laptops trust that root, so browsers work.
Containers do not, so the first `apt-get`, `pip install` or `git clone` inside a
dev container fails with a certificate error, and the usual fixes are copying a
certificate into every Dockerfile or turning off verification.

deacon handles this in two parts.

## deacon's own downloads

When deacon pulls Features and templates from a registry, it trusts the host's
certificate store, plus any bundle in `DEACON_CUSTOM_CA_BUNDLE`. Nothing to
configure.

## Inside your containers, with `--inject-host-ca`

```console
deacon up --inject-host-ca                    # find the corporate roots on the host
deacon up --inject-host-ca /etc/corp/root.pem # or name a PEM bundle
deacon build --inject-host-ca                 # also at build time
```

deacon works out which roots the host trusts beyond the public set, then:

- **at build time**, installs them in a deterministic step of the
  Feature-installation Dockerfile it generates, before any Feature's
  `install.sh` runs;
- **at run time**, writes them into the distribution's trust store before any
  lifecycle hook, and sets six variables that common tools read: `SSL_CERT_FILE`,
  `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `PIP_CERT`, `GIT_SSL_CAINFO`,
  `CURL_CA_BUNDLE`.

We tried it behind exactly such a proxy **[re-run on the announced release]**. On
`alpine:3.20`, `wget https://github.com` inside the container failed the TLS
handshake. After `deacon up --inject-host-ca <bundle>` it succeeded. On Alpine,
deacon warned that it does not write that distribution's system trust store and
fell back to the six variables, which BusyBox `wget` honours. Tools that ignore
those variables need a distribution whose store deacon writes.

## Who gets to turn it on

Only the machine's owner. Injection is enabled by the flag, an environment
variable, or deacon's per-user `settings.json`, and never by anything in the
repository. A `devcontainer.json` cannot enable it, disable it, or point it at a
different certificate. Otherwise a repository could make your containers trust a
certificate of its choosing.

deacon never turns off TLS verification to make a request work, and never edits a
Dockerfile you wrote. If your own Dockerfile needs the certificate at build time,
`SECURITY.md` shows the two-line pattern deacon uses.

## Proxies themselves

Proxy variables (`HTTPS_PROXY` and friends) are Docker's and your configuration's
to pass through; deacon does not change them.
