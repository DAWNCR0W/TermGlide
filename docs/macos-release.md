# macOS release signing

The release workflow can sign the standalone TermGlide executable with Developer ID
and submit it to Apple for notarization. The unsigned configuration keeps the build's
ad-hoc signature. Configure the following GitHub Actions secrets together to enable
the Apple distribution process.

| Secret | Value |
| --- | --- |
| `MACOS_CERTIFICATE_BASE64` | Base64 of a PKCS#12 export containing one Developer ID Application certificate and its private key |
| `MACOS_CERTIFICATE_PASSWORD` | Password protecting that export |
| `APPLE_API_KEY_BASE64` | Base64 of the App Store Connect team API key file in `.p8` format |
| `APPLE_API_KEY_ID` | Key ID for the team API key |
| `APPLE_API_ISSUER_ID` | Issuer UUID for the same team |

Use a disposable macOS runner with Xcode and access to Apple's notarization service.
The release step passes the secrets only to `bash .github/scripts/sign-macos.sh target/release/termglide`.
A partial configuration fails the step. The script imports the signing identity into
a temporary keychain, signs with the hardened runtime and a secure timestamp, and
verifies the signature. It restores the original keychain search list and removes
temporary files on exit.

The script submits a ZIP containing the signed executable and requires Apple's
`Accepted` response before packaging. The existing tarball and checksum contain
the same executable. Gatekeeper can retrieve the ticket online. Apple supports
stapling for app bundles, installer packages and disk images. Standalone binaries
rely on online lookup.

## Verification

Run the local checks on macOS with `bash .github/scripts/test-sign-macos.sh`.
The tests use simulated services and cover the unconfigured, incomplete, accepted,
rejected, offline and certificate-error cases. Check the downloaded executable
after a configured release using these commands.

```console
shasum -a 256 -c SHA256SUMS-macos-aarch64
tar -xzf termglide-macos-aarch64.tar.gz
codesign --verify --strict --verbose=2 termglide
codesign -dv --verbose=4 termglide
./termglide --version
```

Check the signing authority for `Developer ID Application` and the release job for
Apple's acceptance. See [Apple's notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow/)
and [GitHub's certificate installation guide](https://docs.github.com/en/actions/how-tos/deploy/deploy-to-third-party-platforms/sign-xcode-applications).
