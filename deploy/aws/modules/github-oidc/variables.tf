variable "name" {
  type = string
}

variable "push_access" {
  description = "GitHub repository (owner/name) to the ECR repository ARNs its CI may push to."
  type        = map(list(string))
}
