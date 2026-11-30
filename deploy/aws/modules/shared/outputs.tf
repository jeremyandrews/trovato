output "logs_kms_key_arn" {
  value = aws_kms_key.logs.arn
}

output "files_kms_key_arn" {
  value = aws_kms_key.files.arn
}

output "files_copy_kms_key_arn" {
  value = aws_kms_key.files_copy.arn
}

output "secrets_kms_key_arn" {
  value = aws_kms_key.secrets.arn
}

output "external_secrets_role_arn" {
  value = aws_iam_role.external_secrets.arn
}

output "dba_reader_role_arn" {
  value = aws_iam_role.dba_reader.arn
}

output "efs_id" {
  value = aws_efs_file_system.pagefind.id
}

output "alb_security_group_id" {
  value = aws_security_group.alb.id
}

output "shared_secret_names" {
  value = { for k, s in aws_secretsmanager_secret.shared : k => s.name }
}
