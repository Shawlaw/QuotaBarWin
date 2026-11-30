import { render, screen } from '@testing-library/react';
import { describe, test } from 'vitest';
import { GlobalStatusStrip } from './GlobalStatusStrip';
import type { ProviderSnapshot } from '../types';
import { I18nProvider } from '../i18n';
import type { ReactElement } from 'react';

const provider = (status: ProviderSnapshot['status']): ProviderSnapshot => ({
  id: 'test',
  name: 'Test Provider',
  status,
  source: 'remote',
  updatedAt: '2026-06-08T00:00:00.000Z',
  windows: [
    {
      id: 'weekly',
      label: 'Weekly limit',
      used: 1,
      limit: 10,
      unit: 'requests',
      usedPercent: 10,
      remainingPercent: 90,
      resetAt: null,
      resetText: null,
      confidence: 'exact'
    }
  ],
  error: status === 'stale' ? 'Connection timed out' : status === 'error' ? 'Refresh failed' : null,
  diagnostics: null,
  metadata: null
});

function renderWithEnglish(ui: ReactElement) {
  return render(ui, {
    wrapper: ({ children }) => (
      <I18nProvider language="en">{children}</I18nProvider>
    )
  });
}

describe('GlobalStatusStrip', () => {
  test('renders_stale_status_when_provider_is_stale', () => {
    renderWithEnglish(<GlobalStatusStrip providers={[provider('stale')]} />);
    expect(screen.getByText(/Test Provider data is stale/)).toBeInTheDocument();
  });

  test('prioritizes_error_over_stale', () => {
    renderWithEnglish(
      <GlobalStatusStrip providers={[provider('error'), provider('stale')]} />
    );
    expect(screen.getByText(/Test Provider refresh failed/)).toBeInTheDocument();
  });

  test('shows_stale_when_no_error_but_stale_exists', () => {
    renderWithEnglish(
      <GlobalStatusStrip providers={[provider('ok'), provider('stale')]} />
    );
    expect(screen.getByText(/Test Provider data is stale/)).toBeInTheDocument();
  });

  test('flags_cached_data_while_the_refresh_subscription_is_degraded', () => {
    renderWithEnglish(<GlobalStatusStrip providers={[provider('ok')]} degraded />);
    const strip = screen.getByTestId('global-status-strip');
    expect(strip).toHaveTextContent(/^Showing cached data · 1 providers active/);
    expect(strip).not.toHaveClass('global-status--error');
  });

  test('keeps_a_stale_or_failed_provider_visible_while_degraded', () => {
    renderWithEnglish(<GlobalStatusStrip providers={[provider('error')]} degraded />);
    expect(screen.getByTestId('global-status-strip')).toHaveTextContent('Showing cached data · Test Provider refresh failed');
    expect(screen.getByTestId('global-status-strip')).toHaveClass('global-status--error');
  });

  test('counts_an_instance_without_data_by_its_placeholder_status', () => {
    const cold = { ...provider('unknown'), windows: [], error: null };
    renderWithEnglish(<GlobalStatusStrip providers={[provider('ok'), cold]} />);
    expect(screen.getByTestId('global-status-strip')).toHaveTextContent('2 providers active');
  });

  test('surfaces_a_failed_instance_without_data_as_a_refresh_failure', () => {
    const failed = { ...provider('error'), windows: [], error: null };
    renderWithEnglish(<GlobalStatusStrip providers={[failed]} />);
    expect(screen.getByTestId('global-status-strip')).toHaveTextContent('Test Provider refresh failed');
    expect(screen.getByTestId('global-status-strip')).toHaveClass('global-status--error');
  });
});
