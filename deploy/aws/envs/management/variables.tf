variable "home_region" {
  description = "Where the management account's own resources (Identity Center) live."
  type        = string
  default     = "eu-south-1"
}

variable "account_emails" {
  description = "One address per member account; plus addresses on one mailbox work. Leave scratch empty for no scratch account."
  type = object({
    log_archive = string
    prod_eu     = string
    scratch     = string
  })
}

variable "admins" {
  description = "At least two named admins, so recovery never waits on one person (decision 8)."
  type = map(object({
    given_name  = string
    family_name = string
    email       = string
  }))
  validation {
    condition     = length(var.admins) >= 2
    error_message = "Name at least two admins."
  }
}

variable "monthly_budget_usd" {
  description = "An email at 80% forecast and at 100%: about 490 at launch, 255 asleep, and scratch while it exists (about 255)."
  type        = number
  default     = 800
}

variable "billing_emails" {
  type = list(string)
}

variable "page_emails" {
  type    = list(string)
  default = []
  validation {
    condition     = length(var.page_emails) > 0
    error_message = "At least one address: with none, the alerts of this account go to no one (README, step 4)."
  }
}

variable "morning_emails" {
  type    = list(string)
  default = []
  validation {
    condition     = length(var.morning_emails) > 0
    error_message = "At least one address: with none, the alerts of this account go to no one (README, step 4)."
  }
}

variable "trail_region" {
  description = "Where envs/log-archive makes the organization trail (its region variable)."
  type        = string
  default     = "eu-central-1"
}
