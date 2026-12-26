variable "name" {
  type = string
}

variable "account_id" {
  type = string
}

variable "global" {
  description = "Also watch the global services (IAM, STS, sign-in): true only for the us-east-1 instance."
  type        = bool
}

variable "guardduty" {
  description = "Route GuardDuty findings (regional instances)."
  type        = bool
  default     = false
}

variable "operator_role_patterns" {
  description = "Session ARN patterns of the expected operators (the admins' Identity Center role, the bootstrap role), whose IAM changes are morning items."
  type        = list(string)
}

variable "smtp_user_name" {
  description = "The SES SMTP user, any AWS API use of whose key pages. Null: SES is off here and there is no such rule."
  type        = string
  default     = null
}

variable "page_emails" {
  description = "Addresses that page: each admin's own address that forwards to their Pushover alias with emergency priority, never the alias itself, which drops SNS mail (README, Alerts)."
  type        = list(string)
  default     = []
}

variable "day_emails" {
  description = "Addresses for what is urgent by day only: each admin's own address that forwards to their Pushover alias with normal priority."
  type        = list(string)
  default     = []
}

variable "morning_emails" {
  description = "Addresses for morning items."
  type        = list(string)
  default     = []
}

variable "drill_role_patterns" {
  description = "Session ARN patterns of the restore drill's role (modules/drills). It deletes the database copy it made, drill-*, which alerts nobody; anything else it changes or tries to pages."
  type        = list(string)
  default     = []
}

variable "aws_service_role_patterns" {
  description = "Session ARN patterns of AWS service linked roles, whose changes do not page and send no morning item unless the same pattern is also an operator (AWSServiceRoleForSSO is). Null means every AWSServiceRoleFor* session in this account."
  type        = list(string)
  default     = null
}
