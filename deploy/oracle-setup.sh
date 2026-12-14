#!/usr/bin/env bash
# Sets up (or updates) Dopinder on a fresh Ubuntu server, e.g. an Oracle
# Cloud Always Free VM:
#   curl -fsSL https://raw.githubusercontent.com/Amey-VikramSingh/dopinder/master/deploy/oracle-setup.sh | bash
# Run it again any time to pull the latest code and restart.
set -euo pipefail
REPO=https://github.com/Amey-VikramSingh/dopinder.git
DIR=/opt/dopinder
ask() { local v; read -r -s -p "$1" v </dev/tty; echo >&2; printf '%s' "$v"; }

echo "== 1/5 Packages"
sudo apt-get update -qq
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq docker.io docker-compose-v2 git curl iptables-persistent >/dev/null
sudo systemctl enable --now docker >/dev/null

# Rust builds need memory; a swap file keeps small machines from running out.
if ! swapon --show | grep -q /swapfile; then
  sudo fallocate -l 4G /swapfile && sudo chmod 600 /swapfile
  sudo mkswap /swapfile >/dev/null && sudo swapon /swapfile
  echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab >/dev/null
fi

echo "== 2/5 Firewall (web ports 80 and 443)"
for p in 80 443; do
  sudo iptables -C INPUT -p tcp --dport $p -j ACCEPT 2>/dev/null ||
    sudo iptables -I INPUT -p tcp --dport $p -j ACCEPT
done
sudo netfilter-persistent save >/dev/null

echo "== 3/5 Code"
if [ -d "$DIR/.git" ]; then
  sudo git -C "$DIR" pull -q --ff-only
else
  sudo git clone -q "$REPO" "$DIR"
fi

echo "== 4/5 Keys (typed here, saved only on this server)"
ENV="$DIR/.env"
if sudo test -f "$ENV"; then
  echo "Keys already saved. (To change them: sudo rm $ENV and run this again.)"
else
  gemini=$(ask "Gemini API key: ")
  bot=$(ask "Coach bot token from BotFather: ")
  gh=$(ask "GitHub token for the user count (Enter to skip): ")
  ip=$(curl -fsS https://api.ipify.org)
  {
    echo "GEMINI_API_KEY=$gemini"
    echo "CODING_COACH_BOT_TOKEN=$bot"
    [ -n "$gh" ] && echo "GITHUB_PUSH_TOKEN=$gh"
    echo "DOMAIN=${ip//./-}.sslip.io"
  } | sudo tee "$ENV" >/dev/null
  sudo chmod 600 "$ENV"
  unset gemini bot gh
fi
DOMAIN=$(sudo grep '^DOMAIN=' "$ENV" | cut -d= -f2)

echo "== 5/5 Build and start (first build takes 10-20 minutes)"
sudo docker compose -p dopinder -f "$DIR/deploy/compose.yml" --env-file "$ENV" up -d --build

echo
echo "============================================================"
echo " Live: https://$DOMAIN"
echo " (HTTPS can take a minute to switch on after the first start)"
echo " Logs:   sudo docker compose -p dopinder logs -f app"
echo " Update: run the same command again"
echo "============================================================"
