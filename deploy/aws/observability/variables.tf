variable "state_bucket" {
  description = "From deploy/aws/state.tfvars."
  type        = string
}

variable "state_region" {
  description = "From deploy/aws/state.tfvars."
  type        = string
}

variable "state_kms_key_arn" {
  description = "From deploy/aws/state.tfvars."
  type        = string
}

variable "site_host" {
  description = "The host the outside checks ask for: one site, so that the checks stay within Grafana's free 100,000 runs a month."
  type        = string
}

variable "origin_host" {
  description = "The load balancer's own DNS name (kubectl get ingress), asked directly, past Cloudflare."
  type        = string
}

variable "locations" {
  description = "The two public probe locations of the readiness checks; the first also checks DNS. Their addresses must be in origin_checker_cidrs."
  type        = list(string)
  default     = ["Frankfurt", "Paris"]
  validation {
    condition     = length(var.locations) == 2
    error_message = "Two locations: one alone would page for its own trouble, and a third passes the free tier."
  }
}

variable "metrics_datasource_uid" {
  description = "The stack's own Prometheus data source."
  type        = string
  default     = "grafanacloud-prom"
}

# Secret. Given as TF_VAR_*, never in a file here; they are in the state, which
# is encrypted twice (versions.tf).
variable "pushover_app_token" {
  type      = string
  sensitive = true
}

variable "pushover_user_keys" {
  description = "One per admin."
  type        = list(string)
  sensitive   = true
  validation {
    condition     = length(var.pushover_user_keys) > 0
    error_message = "At least one: with none, an outage pages no one."
  }
}

variable "morning_emails" {
  type = list(string)
  validation {
    condition     = length(var.morning_emails) > 0
    error_message = "At least one address: with none, a morning item reaches no one."
  }
}
