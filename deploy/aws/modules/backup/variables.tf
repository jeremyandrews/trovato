variable "name" {
  type = string
}

variable "resource_arns" {
  description = "What is snapshotted daily: the RDS instance."
  type        = list(string)
}

variable "retention_days" {
  description = "How long each daily snapshot and its Frankfurt copy are kept."
  type        = number
  default     = 35
}

variable "scratch" {
  type    = bool
  default = false
}
