variable "name" {
  description = "Instance identifier and resource prefix."
  type        = string
}

variable "vpc_id" {
  type = string
}

variable "subnet_ids" {
  description = "Private subnets, one per availability zone."
  type        = list(string)
}

variable "client_security_group_id" {
  description = "The security group allowed to connect (the cluster's)."
  type        = string
}

variable "instance_class" {
  description = "From the profile: db.t4g.medium at launch, db.t4g.small asleep."
  type        = string
}

variable "multi_az" {
  description = "From the profile: a synchronous standby with automatic failover."
  type        = bool
}

variable "allocated_storage_gb" {
  type    = number
  default = 50
}

variable "max_allocated_storage_gb" {
  description = "Storage autoscaling ceiling."
  type        = number
  default     = 200
}

variable "deletion_protection" {
  description = "False only in the scratch environment, so its destroy runs."
  type        = bool
  default     = true
}
