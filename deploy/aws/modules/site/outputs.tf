output "bucket" {
  value = aws_s3_bucket.files.id
}

output "replica_bucket" {
  value = aws_s3_bucket.replica.id
}

output "web_role_arn" {
  value = aws_iam_role.web.arn
}

output "secrets_reader_role_arn" {
  value = aws_iam_role.secrets_reader.arn
}

output "secret_names" {
  value = { for k, s in aws_secretsmanager_secret.site : k => s.name }
}

output "repository_url" {
  value = aws_ecr_repository.site.repository_url
}

output "repository_arn" {
  value = aws_ecr_repository.site.arn
}

output "efs_access_point_id" {
  value = aws_efs_access_point.pagefind.id
}

output "certificate_arn" {
  value = aws_acm_certificate.site.arn
}

output "certificate_validation_records" {
  description = "Add each as a DNS-only CNAME in Cloudflare."
  # One record per name: a wildcard and its apex share one, and distinct drops
  # the identical duplicate (a key comprehension would fail on it).
  value = distinct([for o in aws_acm_certificate.site.domain_validation_options : {
    name  = o.resource_record_name
    type  = o.resource_record_type
    value = o.resource_record_value
  }])
}

output "replication_rule_id" {
  value = aws_s3_bucket_replication_configuration.files.rule[0].id
}
