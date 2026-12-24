variable "name" {
  type = string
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

variable "cluster_arn" {
  type = string
}

variable "pod_identity_trust_policy" {
  type = string
}

variable "external_secrets_role_arn" {
  type = string
}

variable "database" {
  description = "What a restored copy is made from and stands beside."
  type = object({
    arn                 = string
    kms_key_arn         = string
    subnet_group_arn    = string
    parameter_group_arn = string
  })
}

variable "cache_replication_group_arn" {
  type = string
}

variable "file_bucket_arns" {
  description = "The sites' file buckets, whose versions a restore reads."
  type        = list(string)
}

variable "files_kms_key_arn" {
  type = string
}

variable "secrets_kms_key_arn" {
  type = string
}

variable "site_db_secret_arns" {
  description = "The sites' db-app and db-migrate secrets: a restored database has the site's own roles and passwords."
  type        = list(string)
}

variable "morning_topic_arn" {
  type = string
}

variable "topics_kms_key_arn" {
  type = string
}

variable "zone_subnet_arns" {
  description = "Each availability zone's private subnet: what the unplanned zone drill cuts off."
  type        = map(string)
}

variable "scratch" {
  description = "A throwaway environment: destroy deletes everything."
  type        = bool
  default     = false
}
