# Not secret. Edit before the first apply (README, step 3), then commit.

account_emails = {
  log_archive = "you+trovato-log@example.com"
  prod_eu     = "you+trovato-prod@example.com"
  scratch     = "you+trovato-scratch@example.com"
}

# At least two (decision 8). The user name is what each signs in with.
admins = {
  jeremy = {
    given_name  = "Jeremy"
    family_name = "Andrews"
    email       = "you@example.com"
  }
  second = {
    given_name  = "Second"
    family_name = "Admin"
    email       = "second@example.com"
  }
}

monthly_budget_usd = 600
billing_emails     = ["you@example.com"]
page_emails        = []
morning_emails     = []
