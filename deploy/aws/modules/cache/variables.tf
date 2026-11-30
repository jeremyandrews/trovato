variable "name" {
  type = string
}

variable "vpc_id" {
  type = string
}

variable "subnet_ids" {
  type = list(string)
}

variable "client_security_group_id" {
  type = string
}

variable "node_type" {
  description = "From the profile: cache.t4g.small at launch, cache.t4g.micro asleep."
  type        = string
}

variable "nodes" {
  description = "From the profile: 2 (primary and replica, automatic failover) or 1."
  type        = number
  validation {
    condition     = var.nodes >= 1 && var.nodes <= 3
    error_message = "One to three nodes."
  }
}
