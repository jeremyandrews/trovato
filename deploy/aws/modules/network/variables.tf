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
  # The public subnets are the first four /20s, the private ones from the
  # ninth: the first /18 must hold the public subnets and nothing else
  # (output public_cidr).
  validation {
    condition     = var.az_count >= 2 && var.az_count <= 4
    error_message = "Two to four availability zones."
  }
}

variable "logs_kms_key_arn" {
  description = "KMS key for the flow log group."
  type        = string
}
