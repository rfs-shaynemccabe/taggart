output "logs_bucket" {
  value = module.logs.arn
}

output "replication_role" {
  value = aws_iam_role.replication.arn
}

output "vpc_id" {
  value = module.vpc.vpc_id
}
