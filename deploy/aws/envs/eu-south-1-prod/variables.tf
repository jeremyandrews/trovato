variable "account_id" {
  description = "The prod-eu account (envs/management output prod_account_id). The provider refuses any other."
  type        = string
}

variable "assume_role_arn" {
  description = "Only for the first apply, from the management account: arn:aws:iam::<prod>:role/OrganizationAccountAccessRole. Afterwards the admins' Identity Center session is used directly."
  type        = string
  default     = null
}

variable "profile" {
  description = "launch or sleep: switch with deploy/aws/scripts/set-profile.sh, never by editing this."
  type        = string
  default     = "launch"
}

variable "db_transition" {
  description = "Set by set-profile.sh for the middle step of a switch."
  type        = bool
  default     = false
}

variable "sites" {
  description = "README, Adding a site."
  type = map(object({
    hostnames         = list(string)
    mail_domain       = string
    github_repository = string
    redis_db          = number
    # Present: the site is a hosted network (host based tenancy). README, A hosted network.
    hosted = optional(object({
      network_host = string
      base_domain  = string
    }))
    # The From address of its mail, when not noreply@<mail_domain>.
    mail_from = optional(string)
  }))
}

variable "ses_enabled" {
  description = "Also set up mail over SES (README, Mail over SES). Off: sites mail through Postmark."
  type        = bool
  default     = false
}

variable "admin_cidrs" {
  type = list(string)
}

variable "cloudflare_ipv4" {
  type = list(string)
}

variable "cloudflare_ipv6" {
  type = list(string)
}

variable "origin_checker_cidrs" {
  type    = list(string)
  default = []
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

variable "kubernetes_version" {
  description = "The cluster's minor version: raised one minor at a time, scratch first (README, Upgrading Kubernetes)."
  type        = string
  default     = "1.35"
}

variable "day_emails" {
  description = "What must be acted on within the day but not at night. Empty: morning_emails."
  type        = list(string)
  default     = []
}
