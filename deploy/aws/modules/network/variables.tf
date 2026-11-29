variable "name" {
  description = "Prefix for every resource name."
  type        = string
}

variable "region" {
  description = "The region this network is in."
  type        = string
}

variable "account_id" {
  description = "The AWS account this network is in."
  type        = string
}

variable "cidr" {
  description = "The VPC's address range."
  type        = string
  default     = "10.40.0.0/16"
}

variable "az_count" {
  description = "Availability zones to spread across."
  type        = number
  default     = 3
}

variable "logs_kms_key_arn" {
  description = "KMS key for the flow log group."
  type        = string
}
