# WinGet Submission Draft (`Istiak-ahamed.glassalt`)

Once the VirusTotal scan URL has been added to the `v0.2.1` GitHub Release notes, generate and submit the `microsoft/winget-pkgs` PR using `wingetcreate`:

```powershell
# Install wingetcreate if missing:
# winget install Microsoft.WingetCreate

wingetcreate new https://github.com/Istiak-ahamed/glassalt/releases/download/v0.2.1/glassalt-v0.2.1-x64.zip `
  --out packaging\winget\manifests
```

Recommended metadata values when prompted:
- **PackageIdentifier:** `Istiak-ahamed.glassalt`
- **PackageName:** `glassalt`
- **Publisher:** `Istiak Ahamed`
- **License:** `MIT OR Apache-2.0`
- **ShortDescription:** `Tiny, sub-millisecond macOS-style Liquid Glass Alt+Tab window switcher for Windows 11.`
- **PackageUrl:** `https://github.com/Istiak-ahamed/glassalt`
- **LicenseUrl:** `https://github.com/Istiak-ahamed/glassalt/blob/main/LICENSE-MIT`
- **InstallerType:** `zip` (nested portable binary `glassalt-v0.2.1-x64.exe`, command alias `glassalt`)
- **Verified SHA-256 (`glassalt-v0.2.1-x64.zip`):** `8549bf97ab81ff5a5f9ad27296db306c75a8c2cca64de7e40305e1b13f810a50`
- **Verified SHA-256 (`glassalt-v0.2.1-x64.exe`):** `4f2b07f8eae293309707f63d7c19c7de2956e12304c5e1cbb9ec9a4bba080b5d`

After validating locally with `winget validate --manifest packaging\winget\manifests`, submit to `microsoft/winget-pkgs`:

```powershell
wingetcreate submit packaging\winget\manifests
```
