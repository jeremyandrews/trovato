output "bucket" {
  value = aws_s3_bucket.files.bucket
}

output "fis_templates" {
  description = "Zone to experiment template."
  value       = { for z, t in aws_fis_experiment_template.zone : z => t.id }
}

output "load_token_secret_name" {
  value = aws_secretsmanager_secret.load_token.name
}

output "secrets_reader_role" {
  value = aws_iam_role.secrets_reader.arn
}

output "ops_repository_url" {
  value = aws_ecr_repository.ops.repository_url
}
