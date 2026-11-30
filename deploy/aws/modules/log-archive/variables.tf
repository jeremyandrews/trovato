variable "name" {
  type = string
}

variable "log_account_id" {
  type = string
}

variable "management_account_id" {
  type = string
}

variable "organization_id" {
  type = string
}

variable "retention_days" {
  description = "Object Lock (compliance mode) retention: at least a year, plus room."
  type        = number
  default     = 400
  validation {
    condition     = var.retention_days >= 366
    error_message = "Audit logs are kept at least a year."
  }
}

variable "data_event_bucket_prefixes" {
  description = "Bucket name prefixes whose object reads and writes are recorded."
  type        = list(string)
  default     = ["trovato-"]
}

variable "github_enterprise" {
  description = "The GitHub Enterprise Cloud enterprise slug whose audit log streams here; empty while there is none."
  type        = string
  default     = ""
}
