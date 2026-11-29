variable "name" {
  type = string
}

variable "sending_domains" {
  description = "Domains the sites send from; each needs its DKIM records in Cloudflare (README, Adding a site)."
  type        = list(string)
}

variable "nat_public_ip" {
  description = "The only address the SMTP user may send from."
  type        = string
}

variable "smtp_user_name" {
  type    = string
  default = "trovato-ses-smtp"
}

variable "scratch" {
  description = "The scratch environment: destroy deletes the user and its key."
  type        = bool
  default     = false
}
