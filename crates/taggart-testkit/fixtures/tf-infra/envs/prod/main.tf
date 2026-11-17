module "infra" {
  source         = "../.."
  region         = "us-east-1"
  replica_region = "us-west-2"
  prefix         = "acme-prod"
}

output "logs" {
  value = module.infra.logs_bucket
}
