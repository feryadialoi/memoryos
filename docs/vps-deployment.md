# VPS deployment

MemoryOS runs on the GateOS VPS, for agents on that machine such as AgentOS and, once the steps under
"Public address" are done, for people at `https://memoryos.feryadi.dev`. The server listens on
`127.0.0.1:8280` only, nginx is the only way in from outside, and Postgres is not published. `.github/workflows/deploy.yml` deploys every merge to main: it builds
`ghcr.io/feryadialoi/memoryos:<sha>`, SSHes in as `deploy` and runs `deploy/docker-compose.yml` from
the checkout in `/home/deploy/memoryos`. Only the nginx steps need sudo.

## One-time setup

The `deploy` user, its SSH key (`~/.ssh/gateos_deploy` on the Mac) and Docker come from
[GateOS's VPS setup](https://github.com/feryadialoi/gateos/blob/main/docs/vps-deployment.md).

```bash
ssh -i ~/.ssh/gateos_deploy deploy@ssh.feryadi.dev
git clone https://github.com/feryadialoi/memoryos.git ~/memoryos
cat > ~/memoryos/deploy/.env <<ENV
POSTGRES_PASSWORD=$(openssl rand -hex 32)
MEMORYOS_PUBLISH=127.0.0.1:8280
MEMORYOS_RERANK_MODEL=jina-reranker-v1-turbo-en
MEMORYOS_MEM_LIMIT=1536m
ENV
chmod 600 ~/memoryos/deploy/.env
```

GitHub secrets on this repository: `VPS_HOST` = `ssh.feryadi.dev` (the DNS record Cloudflare does
not proxy), `VPS_USER` = `deploy`, `VPS_SSH_KEY` = the whole `~/.ssh/gateos_deploy`. No registry
token is stored: the deploy job hands the VPS its own short-lived `GITHUB_TOKEN`.

`jina-reranker-v1-turbo-en` keeps memory low: on a Mac the server measured 976 MB with it, 1531 MB
with `bge-reranker-base` and 820 MB with no reranker. It answered 13 of the 15 bench questions; the
two misses were a Chinese question and "what is my nickname?". Not yet measured in the Linux
container. Change the line and deploy again to switch.

## Public address

Once, after the server runs. Steps 1 to 3 need someone with sudo.

1. DNS: an A record `memoryos` with the address of the VPS, proxied by Cloudflare or not.

2. Cloudflare's addresses, so the server sees who really connects:

```bash
{ curl -fsS https://www.cloudflare.com/ips-v4; echo; curl -fsS https://www.cloudflare.com/ips-v6; } \
  | sed '/^$/d; s/.*/set_real_ip_from &;/' | sudo tee /etc/nginx/cloudflare-ips.conf
```

3. The site and its certificate:

```bash
sudo cp /home/deploy/memoryos/deploy/nginx/memoryos.conf /etc/nginx/sites-available/memoryos
sudo ln -sf /etc/nginx/sites-available/memoryos /etc/nginx/sites-enabled/memoryos
sudo nginx -t && sudo systemctl reload nginx
sudo certbot --nginx -d memoryos.feryadi.dev   # choose Redirect
```

4. As `deploy`, turn accounts on. In `~/memoryos/deploy/.env`:

```bash
MEMORYOS_PUBLIC_URL=https://memoryos.feryadi.dev
MEMORYOS_GOOGLE_CLIENT_ID=...
MEMORYOS_GOOGLE_CLIENT_SECRET=...
MEMORYOS_SIGNUP=closed
MEMORYOS_SIGNUP_EMAILS=...
MEMORYOS_CLIENT_IP_HEADER=X-Real-IP
```

```bash
cd ~/memoryos
export MEMORYOS_IMAGE=$(docker inspect memoryos-memoryos-1 --format '{{.Config.Image}}')
docker compose -f deploy/docker-compose.yml up -d --no-build --wait memoryos
```

5. A backup every night, and a test that it restores:

```bash
mkdir -p ~/backups/memoryos
~/memoryos/deploy/backup.sh && ~/memoryos/deploy/backup.sh check
(crontab -l 2>/dev/null; echo '17 3 * * * $HOME/memoryos/deploy/backup.sh >> $HOME/backups/memoryos/backup.log 2>&1') | crontab -
```

The dumps are on the same disk as the database. Copy them to another machine now and then:
`rsync -a deploy@ssh.feryadi.dev:backups/memoryos/ ~/backups/memoryos-vps/`.

6. From outside: `curl -sI https://memoryos.feryadi.dev/` answers 200 with `strict-transport-security`,
   and `https://memoryos.feryadi.dev/metrics` answers 404. Then sign in.

## Keys for an agent

```bash
cd ~/memoryos
docker compose -f deploy/docker-compose.yml exec memoryos memoryos key create \
  --tenant agentos --name agentos --scopes 'agent:agentos.*' --max-trust agent
```

It prints the token once. A process on the VPS reaches the server at `http://127.0.0.1:8280`. A
container reaches it by joining the `memoryos_default` network and using `http://memoryos:6366`,
since the host's loopback is not visible from inside a container.

## Operating it

```bash
cd ~/memoryos
docker compose -f deploy/docker-compose.yml ps
docker compose -f deploy/docker-compose.yml logs -f memoryos
curl -s http://127.0.0.1:8280/readyz
```

Backups and incidents follow [`runbook.md`](runbook.md) with this Compose file.
