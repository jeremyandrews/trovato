output "address" {
  value = aws_db_instance.this.address
}

output "arn" {
  value = aws_db_instance.this.arn
}

output "identifier" {
  value = aws_db_instance.this.identifier
}

output "master_secret_arn" {
  description = "The RDS-managed master secret: read only by the database administration role."
  value       = aws_db_instance.this.master_user_secret[0].secret_arn
}

output "kms_key_arn" {
  value = aws_kms_key.db.arn
}

output "subnet_group" {
  value = { name = aws_db_subnet_group.this.name, arn = aws_db_subnet_group.this.arn }
}

output "parameter_group" {
  value = { name = aws_db_parameter_group.this.name, arn = aws_db_parameter_group.this.arn }
}

output "security_group" {
  value = { id = aws_security_group.db.id, arn = aws_security_group.db.arn }
}

output "allocated_storage_gb" {
  value = var.allocated_storage_gb
}
