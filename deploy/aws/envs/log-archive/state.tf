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
