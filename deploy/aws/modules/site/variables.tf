variable "name" {
  description = "The install's prefix."
  type        = string
}

variable "site" {
  description = "The site's machine name: its namespace, database and resource names."
  type        = string
  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{1,18}[a-z0-9]$", var.site))
    error_message = "3 to 20 characters: lower case letters, digits and hyphens, starting with a letter."
  }
}

variable "hostnames" {
  description = "The site's host names; the first is the certificate's subject."
  type        = list(string)
  validation {
    condition     = length(var.hostnames) > 0
    error_message = "At least one host name."
  }
}

variable "region" {
  type = string
}

variable "account_id" {
  type = string
}

variable "cluster_name" {
  type = string
}

variable "pod_identity_trust_policy" {
  type = string
}

variable "files_kms_key_arn" {
  type = string
}

variable "files_copy_kms_key_arn" {
  type = string
}

variable "secrets_kms_key_arn" {
  type = string
}

variable "external_secrets_role_arn" {
  type = string
}

variable "shared_secret_arns" {
  type = list(string)
}

variable "efs_id" {
  type = string
}

variable "extra_bucket_principal_arns" {
  description = "Principal ARN patterns besides the site's own roles allowed into its buckets: the break-glass admin role, the restore drill role."
  type        = list(string)
  default     = []
}

variable "scratch" {
  type    = bool
  default = false
}
