# Security policy

## Supported versions

There are no releases right now. Security fixes go into the `dev` image.

## Reporting a vulnerability

- Report it privately [on GitHub](https://github.com/ivenos/avet/security/advisories/new).
- Don't open a public issue for it.
- Include the version and the steps to reproduce it.
- You get an answer within a week.

## Verifying the image

Every image carries a build provenance signed by GitHub. Check it with [GitHub CLI](https://cli.github.com/):

```sh
gh attestation verify oci://ghcr.io/ivenos/avet:dev -R ivenos/avet
```
