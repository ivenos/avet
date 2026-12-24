# Security policy

## Supported versions

There is no stable release right now. Security fixes go into the `dev` release and the `dev` image.

## Reporting a vulnerability

- Report it privately [on GitHub](https://github.com/ivenos/avet/security/advisories/new).
- Don't open a public issue for it.
- Include the version and the steps to reproduce it.
- You get an answer within a week.

## Verifying a release

Each image and each AppImage has a signed record of the commit and workflow that built it. Check an image or a file with [GitHub CLI](https://cli.github.com/):

```sh
gh attestation verify oci://ghcr.io/ivenos/avet:dev -R ivenos/avet
gh attestation verify <file> -R ivenos/avet
```
