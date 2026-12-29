import 'package:flutter_test/flutter_test.dart';
import 'package:napaxi/main.dart' show inlinePeerArtifact;
import 'package:napaxi_flutter/napaxi_flutter.dart' as sdk;

void main() {
  test('incoming peer artifacts cannot authorize receiver file access', () {
    for (final uri in [
      'file:///private/fixture.png',
      '/workspace/fixture.png',
      '/private/fixture.png',
      'napaxi-sandbox:///workspace/fixture.png',
    ]) {
      final safe = inlinePeerArtifact(
        sdk.A2AArtifact(
          artifactId: 'fixture',
          uri: uri,
          text: 'caption',
          metadata: const {
            'sandboxPath': '/workspace/fixture.png',
            'sandbox_path': '/workspace/fixture.png',
            'workspace_files_dir': '/private',
            'transport': 'local_blob',
            'dataBase64': 'AQID',
          },
        ),
      );
      expect(safe.uri, isNull);
      expect(safe.metadata, {'data_base64': 'AQID'});
      expect(safe.text, 'caption');
    }
  });
}
