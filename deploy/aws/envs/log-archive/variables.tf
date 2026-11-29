variable "region" {
  description = "Frankfurt: another EU jurisdiction than production's region (decision 1)."
  type        = string
  default     = "eu-central-1"
}

variable "management_account_id" {
  description = "envs/management output management_account_id."
  type        = string
}

variable "log_archive_account_id" {
  description = "envs/management output log_archive_account_id."
  type        = string
}

variable "organization_id" {
  description = "envs/management output organization_id."
  type        = string
}

variable "github_enterprise" {
  description = "The GitHub Enterprise Cloud enterprise slug; empty until the enterprise exists (README, step 10)."
  type        = string
  default     = ""
}

variable "page_emails" {
  description = "As in envs/management."
  type        = list(string)
  default     = []
  validation {
    condition     = length(var.page_emails) > 0
    error_message = "At least one address: with none, the alerts of this account go to no one (README, step 4)."
  }
}

variable "morning_emails" {
  description = "As in envs/management."
  type        = list(string)
  default     = []
  validation {
    condition     = length(var.morning_emails) > 0
    error_message = "At least one address: with none, the alerts of this account go to no one (README, step 4)."
  }
}
