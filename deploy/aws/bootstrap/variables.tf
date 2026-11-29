variable "region" {
  description = "Where the state bucket lives."
  type        = string
  default     = "eu-south-1"
}

variable "organization_id" {
  description = "Empty on the first apply; the organization's id once envs/management has made it (README, step 5)."
  type        = string
  default     = ""
}

variable "admin_permission_set" {
  description = "The Identity Center permission set whose role, in any account of the organization, may read and write state."
  type        = string
  default     = "TrovatoAdmin"
}

variable "member_state" {
  description = "Member account id => the one environment's state its admins may use (README, step 5), e.g. { \"222233334444\" = \"eu-south-1-prod\" }."
  type        = map(string)
  default     = {}
}
