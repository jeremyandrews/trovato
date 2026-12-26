# Not secret: account numbers, host names, networks and addresses. Edit, then
# commit. Secrets are never here (they are written to Secrets Manager by
# deploy/aws/scripts/init-secrets.sh).

# envs/management output prod_account_id (README, step 5).
account_id = "000000000000"

# The networks the admins run kubectl from (README, step 7), each /16 or narrower.
admin_cidrs = ["192.0.2.10/32"]

# The first site is the project website (ruling 3); the hosted network is
# added the same way when it exists (README, Adding a site).
sites = {
  trovato-rs = {
    hostnames         = ["trovato.rs", "www.trovato.rs"]
    mail_domain       = "trovato.rs"
    github_repository = "jeremyandrews/trovato-site"
    redis_db          = 0
  }
}

# https://www.cloudflare.com/ips-v4 and https://www.cloudflare.com/ips-v6 ,
# as of 2026-11-29 (README, Updating Cloudflare's ranges).
cloudflare_ipv4 = [
  "173.245.48.0/20", "103.21.244.0/22", "103.22.200.0/22", "103.31.4.0/22",
  "141.101.64.0/18", "108.162.192.0/18", "190.93.240.0/20", "188.114.96.0/20",
  "197.234.240.0/22", "198.41.128.0/17", "162.158.0.0/15", "104.16.0.0/13",
  "104.24.0.0/14", "172.64.0.0/13", "131.0.72.0/22",
]
cloudflare_ipv6 = [
  "2400:cb00::/32", "2606:4700::/32", "2803:f800::/32", "2405:b500::/32",
  "2405:8100::/32", "2a06:98c0::/29", "2c0f:f248::/32",
]

# Each admin's own address that forwards to their Pushover alias with emergency
# priority, never the alias: it drops SNS mail (README, Alerts).
page_emails    = []
morning_emails = []
# The same for their aliases with normal priority: backups that need
# a look before the night (README, Alerts). Empty: morning_emails.
day_emails = []

# Where the outside checks come from, let past the Cloudflare only rule (README,
# Alerts): Grafana's probe ranges, https://allowlists.grafana.com/synthetics .
origin_checker_cidrs = []
