output "vault_name" {
  value = aws_backup_vault.this.name
}

output "copy_vault_arn" {
  value = aws_backup_vault.copy.arn
}
