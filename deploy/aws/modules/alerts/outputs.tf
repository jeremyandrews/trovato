output "page_topic_arn" {
  value = aws_sns_topic.alerts["page"].arn
}

output "morning_topic_arn" {
  value = aws_sns_topic.alerts["morning"].arn
}
