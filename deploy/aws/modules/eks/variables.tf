variable "name" {
  description = "Cluster name, and the prefix of its roles."
  type        = string
}

variable "account_id" {
  description = "The AWS account the cluster is in."
  type        = string
}

variable "kubernetes_version" {
  description = "Kubernetes minor version. Upgrade one minor at a time, in daytime (README, Upgrading Kubernetes)."
  type        = string
  default     = "1.35"
}

variable "subnet_ids" {
  description = "Private subnets for the control plane's network interfaces."
  type        = list(string)
}

variable "public_access_cidrs" {
  description = "Networks allowed to reach the Kubernetes API: the admins' addresses, never 0.0.0.0/0."
  type        = list(string)
  validation {
    condition     = length(var.public_access_cidrs) > 0 && alltrue([for c in var.public_access_cidrs : try(cidrhost(c, 0) != "" && tonumber(split("/", c)[1]) >= 16, false)])
    error_message = "Name the admins' networks, each /16 or narrower; the API is never open to the internet."
  }
}

variable "admin_role_arns" {
  description = "IAM roles given cluster admin (the admins' Identity Center role)."
  type        = list(string)
  default     = []
}

variable "logs_kms_key_arn" {
  description = "KMS key for the control plane log group."
  type        = string
}
