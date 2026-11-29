variable "region" {
  description = "Where the state bucket lives."
  type        = string
  default     = "eu-south-1"
}

variable "organization_id" {
  description = "Empty on the first apply; the organization's id once envs/management has made it (README, step 5), so the admins' Identity Center role in the member accounts can use the state."
  type        = string
  default     = ""
}

variable "admin_permission_set" {
  description = "The Identity Center permission set whose role, in any account of the organization, may read and write state."
  type        = string
  default     = "TrovatoAdmin"
}
