# Input variables for the hft-hunter static baseline.

variable "region" {
  description = "AWS region to hunt in."
  type        = string
  default     = "ap-northeast-1"
}

variable "availability_zone" {
  description = "Availability zone hosting the probe subnet (verify its zone id with `hunter fleet` AZ mapping)."
  type        = string
  default     = "ap-northeast-1a"
}

variable "vpc_cidr" {
  description = "CIDR block of the hunting VPC."
  type        = string
  default     = "10.77.0.0/16"
}

variable "subnet_cidr" {
  description = "CIDR block of the probe subnet."
  type        = string
  default     = "10.77.1.0/24"
}

variable "operator_cidr" {
  description = "CIDR allowed to SSH into probe instances."
  type        = string
  default     = "0.0.0.0/0"
}

variable "collector_port" {
  description = "TCP port the result collector listens on."
  type        = number
  default     = 9900
}
