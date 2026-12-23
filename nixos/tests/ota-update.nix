# SPDX-FileCopyrightText: 2026 TII (SSRC) and the Ghaf contributors
# SPDX-License-Identifier: Apache-2.0

{ self, ... }:
let
  nodes = {
    adminvm =
      { ... }:
      {
        imports = [
          self.nixosModules.tests-adminvm
        ];
        systemd.services.givc-admin.environment.GIVC_MONITORING = "false";
      };
    hostvm =
      { ... }:
      {
        imports = [
          self.nixosModules.tests-hostvm
          self.nixosModules.tests-writable-storage
        ];
        boot.loader.systemd-boot.enable = true;
        users.mutableUsers = false;
        networking.extraHosts = ''
          # FIXME: Proper retrieve address, or move it to shared-configs.nix
          192.168.101.200 test-updates.example.com
        '';
        givc.host.capabilities.update.enable = true;
      };
    updatevm =
      { pkgs, config, ... }:
      let
        # Design defence: using real bootloader in tests too slow and consume too much space
        # (2GB images per test run created on builder, and copied to local store)
        # so create fake switch-to-configuration script
        software-update-switch = pkgs.writeShellScriptBin "switch-to-configuration" ''
          #!${pkgs.runtimeShell}
          case "$1" in
            boot)
              touch /tmp/switch-to-configuration-boot
            ;;
            *)
              echo "fail!"
              exit 1
            ;;
          esac
        '';

        # nixos-version inaccessible via pkgs.* so fake it
        nixos-version = pkgs.writeShellScriptBin "nixos-version" ''
          echo "Fake version"
          cat <<EOF
          {"nixosVersion": "UPDATE"}
          EOF
        '';

        # Combine everything to a derivation mimicing full system
        software-update = pkgs.symlinkJoin {
          name = "nixos-system-ghaf-host";
          paths = [ software-update-switch ];
          postBuild = ''
            ln -s "${config.system.build.kernel}/${config.system.boot.loader.kernelFile}" $out/kernel
            ln -s ${config.system.modulesTree} $out/kernel-modules

            # Write a bootspec
            ${config.boot.bootspec.writer}

            ln -s ${nixos-version} $out/sw
            mkdir -p $out/specialisation

            echo -n "${config.system.nixos.label}" >$out/nixos-label
            echo -n "${config.boot.kernelPackages.stdenv.hostPlatform.system}" > $out/system
          '';
        };

        # We need way to know path to software update in runtime, we need in updatevm as registered paths
        # which create infinite recursion, so just add script printing out path, then invoke it in test
        find-software-update = pkgs.writeShellScriptBin "find-software-update" ''
          echo ${software-update}
        '';
      in
      {
        imports = [
          self.nixosModules.tests-updatevm
          self.nixosModules.tests-writable-storage
          self.nixosModules.ota-update-server
        ];
        services.nix-serve = {
          enable = true;
          # nix >= 2.35 no longer ships the perl bindings nix-serve depends on
          package = pkgs.nix-serve-ng;
          secretKeyFile = "${./snakeoil/nix-serve.key}";
        };
        services.ota-update-server = {
          enable = true;
          allowedProfiles = [ "ghaf-dev" ];
          publicKey = "test-updates.example.com:/muLakHVUJWxVRPIacpLJatGimj6S3OocBkwOan1VVc=%";
          cachix = "http://test-updates.example.com";
        };
        services.nginx = {
          enable = true;
          virtualHosts."test-updates.example.com" = {
            listen = [
              {
                addr = "192.168.101.200"; # FIXME: hardcoded address
                port = 80;
              }
            ];
            forceSSL = false;
            default = true;
            locations = {
              "/update" = {
                proxyPass = "http://127.0.0.1:${toString config.services.ota-update-server.port}";
              };
              "/api" = {
                proxyPass = "http://127.0.0.1:${toString config.services.ota-update-server.port}";
              };
              "/" = {
                proxyPass = "http://${config.services.nix-serve.bindAddress}:${toString config.services.nix-serve.port}";
              };
            };
          };
        };
        networking.firewall.allowedTCPPorts = [ 80 ];

        # FIXME: move to adminvm/givc OTA update test
        systemd.services.givc-admin.environment.GIVC_MONITORING = "false";
        environment.systemPackages = [ find-software-update ];
      };
  };
in
{
  perSystem =
    { self', ... }:
    {
      vmTests.tests = {
        ota-update-http = {
          module = {
            inherit nodes;
            testScript =
              { nodes, ... }:
              let
                hostvm = nodes.hostvm.system.build.toplevel;
                source = "http://test-updates.example.com";
              in
              ''
                hostvm.wait_for_unit("multi-user.target")
                print(hostvm.succeed("nix-env -p /nix/var/nix/profiles/system --set ${hostvm}"))

                updatevm.wait_for_unit("multi-user.target")
                updatevm.wait_for_unit("ota-update-server.service")

                update = updatevm.succeed("find-software-update").strip()
                updatevm.succeed("mkdir -p /nix/var/nix/profiles/per-user/updates") # FIXME: Move it somewhere into setup phase (or even to module)
                updatevm.succeed(f"ota-update-server register /nix/var/nix/profiles/per-user/updates ghaf-dev {update}")
                print(updatevm.succeed("find /nix/var/nix/profiles/per-user/updates"))
                print(hostvm.succeed("curl -v ${source}/update/ghaf-dev"))
                result = hostvm.succeed("ota-update query --source ${source} --pin-name ghaf-dev --raw --current").strip()
                assert result == update

                # NOTE: Change to readonly directory before ota-upadte invocation, it trigger a bug if directory non-writeable
                #       Keep this quirk in place, to ensure that bug is workarounded
                hostvm.succeed(f"cd /var/empty && ota-update local {result} --source ${source} --pin-name ghaf-dev")

                # Ensure, that `switch-to-configuration boot` is successfully invoked
                hostvm.wait_for_file("/tmp/switch-to-configuration-boot")
              '';
          };
        };
        ## Note: tested by cachix simulator
        ota-update-cachix = {
          module = {
            inherit nodes;
            testScript =
              { nodes, ... }:
              let
                hostvm = nodes.hostvm.system.build.toplevel;
              in
              ''
                hostvm.wait_for_unit("multi-user.target")
                print(hostvm.succeed("nix-env -p /nix/var/nix/profiles/system --set ${hostvm}"))

                updatevm.wait_for_unit("multi-user.target")
                updatevm.wait_for_unit("ota-update-server.service")

                update = updatevm.succeed("find-software-update").strip()
                updatevm.succeed("mkdir -p /nix/var/nix/profiles/per-user/updates") # FIXME: Move it somewhere into setup phase (or even to module)
                updatevm.succeed(f"ota-update-server register /nix/var/nix/profiles/per-user/updates ghaf-dev {update}")

                print(hostvm.succeed("ota-update get"))
                # NOTE: Change to readonly directory before ota-upadte invocation, it trigger a bug if directory non-writeable
                #       Keep this quirk in place, to ensure that bug is workarounded
                hostvm.succeed("cd /var/empty && ota-update cachix --cachix-host http://test-updates.example.com ghaf-dev || (sleep 10 && exit 1)")

                # Ensure, that `switch-to-configuration boot` is successfully invoked
                hostvm.wait_for_file("/tmp/switch-to-configuration-boot")
              '';
          };
        };
        ota-update-givc = {
          module = {
            inherit nodes;
            testScript =
              { nodes, ... }:
              let
                hostvm = nodes.hostvm.system.build.toplevel;
                admin = builtins.head nodes.adminvm.givc.admin.addresses;
                expected = "givc-ghaf-host.service"; # Name which we _expect_ to see registered in admin server's registry
                tls = nodes.adminvm.givc.admin.tls.enable;
                cli = "${self'.packages.givc-admin.cli}/bin/givc-cli";
                cliArgs =
                  "--name ${admin.name} --addr ${admin.addr} --port ${admin.port} "
                  + "${
                    if tls then
                      "--cacert /etc/givc/ca-cert.pem --cert /etc/givc/cert.pem --key /etc/givc/key.pem"
                    else
                      "--notls"
                  }";
              in
              ''
                hostvm.wait_for_unit("multi-user.target")

                # Create default system profile symlink
                print(hostvm.succeed("nix-env -p /nix/var/nix/profiles/system --set ${hostvm}"))
                updatevm.wait_for_unit("multi-user.target")
                updatevm.wait_for_unit("ota-update-server.service")
                update = updatevm.succeed("find-software-update").strip()
                updatevm.succeed("mkdir -p /nix/var/nix/profiles/per-user/updates") # FIXME: Move it somewhere into setup phase (or even to module)
                updatevm.succeed(f"ota-update-server register /nix/var/nix/profiles/per-user/updates ghaf-dev {update}")

                adminvm.wait_for_unit("multi-user.target")

                import time
                with subtest("setup services"):
                    hostvm.wait_for_unit("givc-ghaf-host.service")
                    adminvm.wait_for_unit("givc-admin.service")
                    adminvm.wait_for_unit("multi-user.target")
                    hostvm.wait_for_unit("multi-user.target")
                    time.sleep(1)
                    # Ensure, that hostvm's agent registered in admin service. It take ~10 seconds to spin up and register itself
                    print(hostvm.succeed("${cli} ${cliArgs} test ensure --retry 60 --type 0 ${expected}"))

                update = updatevm.succeed("find-software-update").strip()
                with subtest("OTA"):
                    print(hostvm.succeed("${cli} ${cliArgs} update list"))
                    print(hostvm.succeed("${cli} ${cliArgs} update cachix --cachix-host http://test-updates.example.com ghaf-dev || (sleep 10 && exit 1)"))
                    # Ensure, that `switch-to-configuration boot` is successfully invoked
                    hostvm.wait_for_file("/tmp/switch-to-configuration-boot")
                    print(hostvm.succeed("${cli} ${cliArgs} update list"))
              '';
          };
        };
      };
    };
}
