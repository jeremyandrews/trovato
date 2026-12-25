output "page_topic_arn" {
  value = aws_sns_topic.alerts["page"].arn
}

output "morning_topic_arn" {
  value = aws_sns_topic.alerts["morning"].arn
}

output "kms_key_arn" {
  value = aws_kms_key.topics.arn
}

output "topic_arns" {
  description = "page, day and morning."
  value       = { for k, t in aws_sns_topic.alerts : k => t.arn }
}
