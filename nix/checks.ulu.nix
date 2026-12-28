{ self, ... }:
{
  perSystem =
    { pkgs, self', ... }:
    {
      checks = {
        tty = import ./tests/vm-test.nix {
          inherit pkgs;
          zeppelin = self'.packages.default;
        };
        # takes about half an hour.
        beside = import ./tests/beside-test.nix {
          inherit pkgs;
          zeppelin = self'.packages.default;
        };
        session = import ./tests/session-test.nix {
          inherit pkgs;
          inherit (self.nixosModules) default;
          zeppelin = self'.packages.default;
        };
      };
    };
}
