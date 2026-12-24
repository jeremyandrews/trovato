variable "name" {
  type = string
}

variable "region" {
  type = string
}

variable "account_id" {
  type = string
}

variable "vpc_id" {
  type = string
}

variable "private_subnet_ids" {
  type = list(string)
}

variable "cluster_name" {
  type = string
}

variable "cluster_security_group_id" {
  type = string
}

variable "pod_identity_trust_policy" {
  type = string
}

variable "db_master_secret_arn" {
  type = string
}

variable "db_kms_key_arn" {
  type = string
}

variable "cloudflare_ipv4" {
  description = "Cloudflare's IPv4 ranges (https://www.cloudflare.com/ips-v4)."
  type        = list(string)
}

variable "cloudflare_ipv6" {
  description = "Cloudflare's IPv6 ranges (https://www.cloudflare.com/ips-v6)."
  type        = list(string)
}

variable "origin_checker_cidrs" {
  description = "The external checker's probe addresses, allowed to the origin directly (decision 11, rule 4)."
  type        = list(string)
  default     = []
}

variable "scratch" {
  description = "A throwaway environment: secrets are deleted at once on destroy."
  type        = bool
  default     = false
}

variable "nat_public_ip" {
  description = "The cluster's own outbound address: the failover drill's load reaches the load balancer from it (decision 20)."
  type        = string
}
