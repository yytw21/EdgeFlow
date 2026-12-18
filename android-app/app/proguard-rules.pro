# Only the lightweight X25519 primitive of BouncyCastle is used; it is referenced directly,
# so R8 can shrink the rest of the provider.
-dontwarn org.bouncycastle.**
