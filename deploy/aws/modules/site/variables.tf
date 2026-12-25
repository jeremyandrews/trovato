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
  # Namespaces and names the platform uses itself: a site called trovato-dba
  # would share the namespace holding the RDS master password; shared would
  # share the shared secrets' prefix. The site also names its database, so
  # never one PostgreSQL or RDS has itself.
  validation {
    condition     = !contains(["default", "dba", "drill", "shared", "external-secrets", "trovato-dba", "trovato-drill", "observability", "trovato-observability", "trovato-break-glass", "release", "builder", "ops", "postgres", "template0", "template1", "rdsadmin"], var.site) && !can(regex("^(kube|eks|amazon|aws)-", var.site))
    error_message = "That name is the platform's own (default, dba, drill, observability, shared, external-secrets, trovato-dba, trovato-drill, trovato-observability, trovato-break-glass, the image repositories release, builder and ops, the databases postgres, template0, template1 and rdsadmin, or kube-, eks-, amazon-, aws-)."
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
