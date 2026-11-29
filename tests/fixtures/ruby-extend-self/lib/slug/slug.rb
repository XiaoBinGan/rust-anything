module Slug
  # @param text [String]
  # @return [Integer]
  def size(text) = text.length

  extend self

  # @param text [String]
  # @return [String]
  def make(text) = text.downcase.gsub(/\s+/, "-")

  # @param text [String]
  # @return [String]
  def flip(text) = text.reverse

  private

  def helper(text) = text
end
