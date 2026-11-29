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
  description = "An email at 80% forecast and at 100%: about 485 at launch, 245 asleep."
  type        = number
  default     = 600
}

variable "billing_emails" {
  type = list(string)
}

variable "page_emails" {
  type    = list(string)
  default = []
}

variable "morning_emails" {
  type    = list(string)
  default = []
}
