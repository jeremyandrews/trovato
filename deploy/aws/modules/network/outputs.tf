output "vpc_id" {
  value = aws_vpc.this.id
}

output "vpc_cidr" {
  value = aws_vpc.this.cidr_block
}

output "private_subnet_ids" {
  value = aws_subnet.private[*].id
}

output "public_subnet_ids" {
  value = aws_subnet.public[*].id
}

output "nat_public_ip" {
  description = "The one address all outbound traffic leaves from (the SES SMTP user is limited to it)."
  value       = aws_eip.nat.public_ip
}
