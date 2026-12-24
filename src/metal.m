#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <time.h>

int kh_metal_available(void) {
    @autoreleasepool {
        return [MTLCreateSystemDefaultDevice() newCommandQueue] != nil;
    }
}

// Fixed operation only. No source, shaders or device selection from the caller.
int kh_metal_copy(size_t bytes, unsigned iterations, uint64_t *elapsed) {
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [device newCommandQueue];
        if (!queue) return 1;
        id<MTLBuffer> src = [device newBufferWithLength:bytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> dst = [device newBufferWithLength:bytes options:MTLResourceStorageModeShared];
        if (!src || !dst) return 2;
        uint8_t *input = src.contents;
        for (size_t i = 0; i < bytes; i++) input[i] = (uint8_t)(i ^ (i >> 8));
        for (unsigned pass = 0; pass < 2; pass++) {
            memset(dst.contents, 0, bytes);
            uint64_t start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            id<MTLCommandBuffer> cmd = [queue commandBuffer];
            id<MTLBlitCommandEncoder> blit = [cmd blitCommandEncoder];
            if (!blit) return 3;
            for (unsigned n = 0; n < (pass ? iterations : 1); n++) {
                [blit copyFromBuffer:src sourceOffset:0 toBuffer:dst destinationOffset:0 size:bytes];
            }
            [blit endEncoding];
            [cmd commit];
            [cmd waitUntilCompleted];
            *elapsed = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - start;
            if (cmd.status != MTLCommandBufferStatusCompleted || !*elapsed) return 4;
            if (memcmp(src.contents, dst.contents, bytes)) return 5;
        }
        return 0;
    }
}
