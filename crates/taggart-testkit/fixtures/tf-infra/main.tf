terraform {
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 5.0"
    }
  }
}

provider "aws" {
  region = var.region
}

provider "aws" {
  alias  = "replica"
  region = var.replica_region
}

locals {
  name = "${var.prefix}-${data.aws_caller_identity.me.account_id}"
}

module "logs" {
  source = "./modules/bucket"
  name   = "${local.name}-logs"
  tags   = var.tags
}

module "replica" {
  source = "./modules/bucket"
  name   = "${local.name}-replica"
  providers = {
    aws = aws.replica
  }
}

module "vpc" {
  source  = "terraform-aws-modules/vpc/aws"
  version = "5.8.1"
  name    = local.name
}

resource "aws_s3_bucket_replication_configuration" "logs" {
  bucket = module.logs.id
  role   = aws_iam_role.replication.arn
  rule {
    status = "Enabled"
    destination {
      bucket = module.replica.arn
    }
  }
}
