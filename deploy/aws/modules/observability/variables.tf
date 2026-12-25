variable "name" {
  type = string
}

variable "region" {
  type = string
}

variable "topic_arns" {
  description = "modules/alerts: page, day and morning."
  type        = map(string)
}

variable "db_identifier" {
  type = string
}

variable "db_storage_gb" {
  description = "The size the database's disk started with."
  type        = number
}

variable "backup_vault_name" {
  type = string
}

variable "cache_replication_group_id" {
  type = string
}

variable "cache_nodes" {
  type = number
}

variable "file_buckets" {
  description = "Per site: its bucket, the copy in the other region, and the replication rule."
  type        = map(object({ bucket = string, replica = string, rule = string }))
}

variable "external_secrets_role_arn" {
  type = string
}

variable "secrets_kms_key_arn" {
  type = string
}

variable "scratch" {
  type = bool
}
