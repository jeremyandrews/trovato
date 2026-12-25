output "secret_name" {
  value = aws_secretsmanager_secret.collector.name
}

output "secrets_reader_role" {
  value = aws_iam_role.secrets_reader.arn
}
