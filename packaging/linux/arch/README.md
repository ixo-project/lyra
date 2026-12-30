# Publishing Lyra to the Arch User Repository (AUR)

Lyra ships an automated `publish-aur` job in `.github/workflows/release.yml` that publishes the prebuilt **`lyra-bin`** package whenever you push a stable release tag (`v0.1.0`, `v0.2.0`, etc.) or trigger **Release** manually with `publish_aur = true`.

## One-Time Setup

### 1. Create an AUR account & SSH key
1. Register or sign in at <https://aur.archlinux.org/register>.
2. Generate a dedicated Ed25519 SSH key on your machine:
   ```bash
   ssh-keygen -t ed25519 -C "lyra-aur-ci" -f ~/.ssh/aur_lyra -N ""
   cat ~/.ssh/aur_lyra.pub
   ```
3. Copy the entire output of `~/.ssh/aur_lyra.pub` and paste it into **AUR → My Account → SSH Public Key**.
4. Verify SSH access once locally:
   ```bash
   ssh -i ~/.ssh/aur_lyra -T aur@aur.archlinux.org
   ```

### 2. Configure GitHub Repository Secrets & Variables
Open **GitHub Repo → Settings → Secrets and variables → Actions**:

**Secrets (Required for AUR auto-publish):**
| Name | Value |
|---|---|
| `AUR_SSH_PRIVATE_KEY` | Full contents of `~/.ssh/aur_lyra` (including `-----BEGIN OPENSSH PRIVATE KEY-----` and `-----END OPENSSH PRIVATE KEY-----`) |
| `AUR_USERNAME` | Your AUR username (used for git author & maintainer line) |
| `AUR_EMAIL` | Your AUR account email address |

**Variables (Optional):**
| Name | Default | Description |
|---|---|---|
| `AUR_PACKAGE_NAME` | `lyra-bin` | AUR package repository name (`ssh://aur@aur.archlinux.org/<name>.git`) |

> **Auto-Update (Windows / Linux / macOS)** needs **zero extra secrets** — it uses GitHub Actions' built-in `GITHUB_TOKEN` to publish `latest.json` and installers directly to GitHub Releases.

## Installing on Arch Linux
Once the first release publishes `lyra-bin`:
```bash
yay -S lyra-bin
# or
paru -S lyra-bin
```
