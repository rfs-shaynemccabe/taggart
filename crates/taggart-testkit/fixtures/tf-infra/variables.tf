variable "region" {
  type = string
}

variable "replica_region" {
  type    = string
  default = "us-west-2"
}

variable "prefix" {
  type = string
}

variable "tags" {
  type    = map(string)
  default = {}
}
