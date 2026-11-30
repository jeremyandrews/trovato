variable "name" {
  description = "Prefix of every resource: `trovato` in production, `trovato-scratch` for a throwaway copy."
  type        = string
}

variable "profile" {
  description = "launch (three nodes over three zones, Multi-AZ database, Valkey primary and replica) or sleep (the smallest safe size). README, Sleeping and waking the platform."
  type        = string
  default     = "launch"
  validation {
    condition     = contains(["launch", "sleep"], var.profile)
    error_message = "profile is launch or sleep."
  }
}

variable "db_transition" {
  description = "The middle step of a profile switch (set-profile.sh sets it): the sleep instance class with Multi-AZ on."
  type        = bool
  default     = false
}

variable "sites" {
  description = "The Trovato sites this install hosts (README, Adding a site)."
  type = map(object({
    hostnames         = list(string)
    mail_domain       = string
    github_repository = string
    # Valkey logical database, 0 to 15, one per site: sites share the cache
    # cluster but never a key.
    redis_db = number
  }))
  validation {
    condition     = length(distinct([for s in values(var.sites) : s.redis_db])) == length(var.sites) && alltrue([for s in values(var.sites) : s.redis_db >= 0 && s.redis_db <= 15])
    error_message = "Each site needs its own redis_db between 0 and 15."
  }
}

variable "admin_permission_set" {
  description = "The Identity Center permission set the admins use here (envs/management)."
  type        = string
  default     = "TrovatoAdmin"
}

variable "admin_cidrs" {
  description = "Networks the admins reach the Kubernetes API from."
  type        = list(string)
}

variable "kubernetes_version" {
  type    = string
  default = "1.35"
}

variable "vpc_cidr" {
  type    = string
  default = "10.40.0.0/16"
}

variable "cloudflare_ipv4" {
  type = list(string)
}

variable "cloudflare_ipv6" {
  type = list(string)
}

variable "origin_checker_cidrs" {
  type    = list(string)
  default = []
}

variable "page_emails" {
  type    = list(string)
  default = []
}

variable "morning_emails" {
  type    = list(string)
  default = []
}

variable "scratch" {
  description = "A throwaway copy: no deletion protection, no vault lock, buckets emptied on destroy."
  type        = bool
  default     = false
}
