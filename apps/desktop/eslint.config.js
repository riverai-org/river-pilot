import js from '@eslint/js';
import ts from 'typescript-eslint';
import hooks from 'eslint-plugin-react-hooks';

export default ts.config(
  {
    ignores: [
      'vendor/**',
      'dist/**',
      'node_modules/**',
      'src-tauri/**',
      'target/**',
      'harness/**',
      'ios/**/.build/**',
      'android/**/build/**',
      'test-results/**',
      'scripts/**',
      'eslint.config.js',
      'wdio.conf.mjs',
    ],
  },
  js.configs.recommended,
  ...ts.configs.recommended,
  {
    files: ['tests/**/*.mjs'],
    languageOptions: {
      globals: {
        process: 'readonly',
        fetch: 'readonly',
        setTimeout: 'readonly',
        clearTimeout: 'readonly',
        location: 'readonly',
        document: 'readonly',
        window: 'readonly',
        Event: 'readonly',
        DragEvent: 'readonly',
        navigator: 'readonly',
        DataTransfer: 'readonly',
        PointerEvent: 'readonly',
        MouseEvent: 'readonly',
      },
    },
  },
  {
    files: ['src/**/*.{ts,tsx}'],
    plugins: { 'react-hooks': hooks },
    rules: hooks.configs.recommended.rules,
  },
);
