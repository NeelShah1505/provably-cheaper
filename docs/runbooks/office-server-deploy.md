# Aegis Office Server Deployment Guide

This guide walks you step-by-step through deploying the complete **Aegis AI Gateway & Dashboard** stack onto an on-premise / office Linux server (Ubuntu/Debian) using Docker Compose.

---

## Architecture Overview

```mermaid
graph TD
    Client["Client / SDK / Browser"] --> ReverseProxy["Reverse Proxy (Caddy / Nginx / Direct)"]
    ReverseProxy -->|Port 3000| Web["Next.js Web Dashboard"]
    ReverseProxy -->|Port 8080| Gateway["Aegis Gateway (Rust)"]
    Gateway --> Postgres["PostgreSQL 16 (Port 5432)"]
    Gateway --> Redis["Redis 7 (Port 6379)"]
    Gateway --> Qdrant["Qdrant Vector DB (Port 6333/6334)"]
    Gateway --> Providers["Upstream LLMs (OpenAI, Anthropic, Gemini...)"]
```

---

## Step 1: Connect to Your Office Server via SSH

From your local machine (PowerShell or Terminal), connect to the office server:

```bash
ssh <username>@<SERVER_IP>
```
*(Replace `<username>` with `root` or your server's sudo user, e.g., `ssh ubuntu@192.168.1.100`)*. Enter your server password when prompted.

---

## Step 2: Install Docker & Docker Compose (If Not Installed)

Check if Docker is already installed:
```bash
docker --version && docker compose version
```

If either is missing, run this clean one-line installation on Ubuntu/Debian:

```bash
# 1. Update and install prerequisites
sudo apt-get update && sudo apt-get install -y ca-certificates curl gnupg

# 2. Add Docker's official GPG key and repo
sudo install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://download.docker.com/linux/ubuntu/gpg | sudo gpg --dearmor -o /etc/apt/keyrings/docker.gpg
sudo chmod a+r /etc/apt/keyrings/docker.gpg

echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.gpg] https://download.docker.com/linux/ubuntu $(. /etc/os-release && echo "$VERSION_CODENAME") stable" | sudo tee /etc/apt/sources.list.d/docker.list > /dev/null

# 3. Install Docker Engine and Compose plugin
sudo apt-get update
sudo apt-get install -y docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin

# 4. Enable Docker and add your user to docker group (avoids typing sudo every time)
sudo systemctl enable --now docker
sudo usermod -aG docker $USER
newgrp docker
```

Verify with `docker ps` — it should return an empty table without permission errors.

---

## Step 3: Transfer the Aegis Codebase to the Server

### Option A: Via Git (Recommended if using a Git remote)
```bash
git clone <YOUR_GIT_REPO_URL> aegis
cd aegis
```

### Option B: Direct Sync from Your Local Windows Machine
From your local Windows PowerShell (in `D:\Projects\tokenator`):
```powershell
# Using scp to transfer project files (excluding build cache and target)
rsync -avz --exclude 'target' --exclude '.next' --exclude 'node_modules' . <username>@<SERVER_IP>:~/aegis/
```
*Or compress and scp:*
```powershell
tar --exclude="target" --exclude=".next" --exclude="node_modules" -czf aegis.tar.gz .
scp aegis.tar.gz <username>@<SERVER_IP>:~/
# On the server:
mkdir -p ~/aegis && tar -xzf ~/aegis.tar.gz -C ~/aegis && cd ~/aegis
```

---

## Step 4: Configure Production Environment Variables

On the server, navigate to the `infra/` folder and create `self-hosted.env`:

```bash
cd ~/aegis/infra
cp self-hosted.env.example self-hosted.env
```

Generate your cryptographic secrets:
```bash
# Generate Master Key (32 bytes base64)
openssl rand -base64 32

# Generate random passwords for Postgres and Redis
openssl rand -hex 16   # for Postgres
openssl rand -hex 16   # for Redis
```

Now edit `self-hosted.env` with `nano self-hosted.env`:

```env
# =============================================================================
# REQUIRED SECRETS
# =============================================================================
POSTGRES_PASSWORD=your_generated_postgres_password_here
REDIS_PASSWORD=your_generated_redis_password_here
AEGIS_MASTER_KEY=your_generated_32_byte_base64_master_key_here

# =============================================================================
# NETWORK & ACCESS URLs
# =============================================================================
# Case A: If accessing via direct IP (replace 192.168.1.100 with your office server IP):
AEGIS_APP_URL=http://192.168.1.100:3000
AEGIS_API_PUBLIC_URL=http://192.168.1.100:8080

# Case B: If using a domain or reverse proxy (e.g. Nginx/Caddy):
# AEGIS_APP_URL=https://aegis.your-office.com
# AEGIS_API_PUBLIC_URL=https://aegis.your-office.com/api

# =============================================================================
# PORT BINDINGS
# =============================================================================
# IMPORTANT: Bind to 0.0.0.0 so devices on your office network can connect!
GATEWAY_BIND=0.0.0.0
WEB_BIND=0.0.0.0

# Who may tell the gateway a client's address (audit A-007).
# Case A, devices connect straight to the published ports with no proxy in front:
AEGIS_TRUSTED_PROXIES=none
# Case B, behind Nginx/Caddy/aaPanel on this server: replace `none` with the Docker
# network the proxy connects from (`docker network inspect aapanel` shows its subnet,
# e.g. 172.18.0.0/16). Do not trust the office LAN's own range while the ports are open on
# 0.0.0.0, or any device on it could claim another device's address.

# Storage users & DB
POSTGRES_USER=aegis
POSTGRES_DB=aegis
AEGIS_REGION=office-prod

# Logging & Performance
RUST_LOG=info,aegis_gateway=info
```

> [!IMPORTANT]
> **Backup your `AEGIS_MASTER_KEY`!**
> This key encrypts all provider API credentials in Postgres using AES-256-GCM. If you lose this key, stored credentials cannot be decrypted.

---

## Step 5: Build and Start the Services


From the `~/aegis` repository root on the server:

```bash
docker compose -f infra/docker-compose.self-hosted.yml --env-file infra/self-hosted.env up -d --build
```

Docker will:
1. Start PostgreSQL 16 with data checksums on a persistent volume.
2. Start Redis 7 with AOF persistence enabled.
3. Start Qdrant vector database.
4. Compile the Rust Gateway (`aegis-gateway`) in release mode with strip optimization.
5. Build the Next.js Web Dashboard with standalone runtime.

### Check Container Status
```bash
docker compose -f infra/docker-compose.self-hosted.yml ps
```
You should see all 5 containers in **healthy** / **running** state:
- `aegis-self-hosted-postgres-1` (healthy)
- `aegis-self-hosted-redis-1` (healthy)
- `aegis-self-hosted-qdrant-1` (running)
- `aegis-self-hosted-gateway-1` (healthy)
- `aegis-self-hosted-web-1` (running)

---

## Step 6: Pricing and the First Owner

The database migrations run automatically on gateway startup, and they write the model
pricing table (migration 0028 carries the providers' 2026-10-25 prices). Nothing else is
needed for pricing. **Do not run `scripts/seed.sql` on a server.** It no longer touches
prices: it used to rewrite the pricing table, and run after the migrations it put the
2026-09-21 prices back and re-activated models their providers have shut down. All it still
does is create a development organisation, user and API key, whose credentials are published
in this repository: on a server they would be a platform-admin login anyone can read
(decision D-022). It refuses to run without `-v i_am_local_dev=yes` or on a database not
named like a local one (`aegis_dev`, `aegis_test*`, ...). Never pass `-v i_am_local_dev=yes`
on a server.

Instead, create the first owner:

1. Open `http://<SERVER_IP>:3000/signup` and sign up with your own email and a passphrase of
   at least 12 characters. This creates your account and an organisation you own.
2. Only if this account must also manage every organisation (platform admin, `/api/admin/*`),
   grant that in the database. The API never grants it, on purpose:

```bash
docker exec -i $(docker compose -f infra/docker-compose.self-hosted.yml ps -q postgres) \
  psql -U aegis -d aegis -c "UPDATE users SET is_admin = true WHERE email = 'you@your-company.com';"
```

> [!IMPORTANT]
> **Upgrading a server where the old seed ran?** Migration 0030 revokes the seed's API key
> and disables `dev@aegis.local` while it still has the published password. Sign up as above,
> then, if the `Development Org` holds data you need, make your new account its owner:
>
> ```bash
> docker exec -i $(docker compose -f infra/docker-compose.self-hosted.yml ps -q postgres) \
>   psql -U aegis -d aegis -c "INSERT INTO org_memberships (org_id, user_id, role) SELECT '00000000-0000-0000-0000-000000000010', id, 'owner' FROM users WHERE email = 'you@your-company.com' ON CONFLICT (org_id, user_id) DO NOTHING;"
> ```

---

## Step 7: Verify Everything is Working

### 1. Verify Gateway Health
From the server or your workstation:
```bash
curl http://<SERVER_IP>:8080/health
```
**Expected Response**:
```json
{"status":"ok","version":"0.1.0","region":"office-prod","uptime_seconds":15,"dependencies":[{"name":"store","status":"ok","latency_ms":0.12},{"name":"database","status":"ok","latency_ms":0.45}]}
```

### 2. Verify an LLM Request & Caching
Create an API key in the dashboard (**API Keys**, see 3 below; the key is shown once), then
test the gateway with it:
```bash
curl -X POST http://<SERVER_IP>:8080/v1/chat/completions \
  -H "Authorization: Bearer <YOUR_AEGIS_API_KEY>" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "mock/mock-premium",
    "messages": [{"role": "user", "content": "Hello Aegis!"}],
    "temperature": 0.0
  }'
```

### 3. Open the Dashboard in Your Browser
Open your browser and visit:
```
http://<SERVER_IP>:3000
```
- Log in with the account you signed up with in Step 6.
- Head to **Settings -> Providers** to add your company's live OpenAI / Anthropic / Google keys.
- Create new scoped API keys for your engineering team in **API Keys**.

---

## Step 8: (Optional) Set Up Nginx / Caddy Reverse Proxy (Port 80/443)

If you want to access Aegis cleanly on ports 80/443 with SSL or a domain name:

### Option A: Using Caddy (Automatic HTTPS)
Install Caddy:
```bash
sudo apt install -y debian-keyring debian-archive-keyring apt-transport-https curl
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' | sudo gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' | sudo tee /etc/apt/sources.list.d/caddy-stable.list
sudo apt update && sudo apt install caddy
```

Create `/etc/caddy/Caddyfile`:
```caddy
aegis.your-domain.com {
    # Web dashboard
    reverse_proxy 127.0.0.1:3000

    # API gateway path routing
    handle /v1/* {
        reverse_proxy 127.0.0.1:8080
    }
    handle /api/* {
        reverse_proxy 127.0.0.1:8080
    }
    handle /health {
        reverse_proxy 127.0.0.1:8080
    }
}
```
Reload Caddy:
```bash
sudo systemctl reload caddy
```

---

## Operations & Maintenance Cheatsheet

| Task | Command |
| :--- | :--- |
| **View Gateway Logs** | `docker compose -f infra/docker-compose.self-hosted.yml logs -f gateway` |
| **View Web Logs** | `docker compose -f infra/docker-compose.self-hosted.yml logs -f web` |
| **Restart Stack** | `docker compose -f infra/docker-compose.self-hosted.yml restart` |
| **Stop Stack** | `docker compose -f infra/docker-compose.self-hosted.yml down` |
| **Deploy Code Updates** | `git pull && docker compose -f infra/docker-compose.self-hosted.yml up -d --build` |
| **Database Backup** | `docker exec -t $(docker compose -f infra/docker-compose.self-hosted.yml ps -q postgres) pg_dump -U aegis aegis > backup_$(date +%F).sql` |
| **Database Restore** | `docker exec -i $(docker compose -f infra/docker-compose.self-hosted.yml ps -q postgres) psql -U aegis -d aegis < backup.sql` |
